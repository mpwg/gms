// SPDX-License-Identifier: AGPL-3.0-or-later

//! #91. Device management compared with unmodified Jellyfin 12.4.0,
//! using only synthetic authenticated clients.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header, request::Builder},
};
use gms_store::accounts;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

#[path = "devices/commands.rs"]
mod commands;
#[path = "devices/members.rs"]
mod members;
#[path = "devices/sessions.rs"]
mod sessions;
#[path = "devices/sync_play.rs"]
mod sync_play;

async fn call(
    app: &Router,
    request: Builder,
    token: Option<&str>,
    body: Option<Value>,
    expected: StatusCode,
) -> Value {
    let mut request = request;
    if let Some(token) = token {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{token}""#),
        );
    }
    let body = if let Some(dto) = body {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(dto.to_string())
    } else {
        Body::empty()
    };
    let request = request.body(body).unwrap();
    let path = request.uri().path().to_owned();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), expected, "{path}");
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    if path.starts_with("/Sessions/")
        && matches!(expected, StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST)
        && parts
            .headers
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| v == "text/plain")
    {
        assert_eq!(bytes.as_ref(), b"Error processing request.");
        return Value::Null;
    }
    if matches!(
        expected,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NO_CONTENT
    ) {
        assert!(bytes.is_empty());
        return Value::Null;
    }
    if parts.headers[header::CONTENT_TYPE] == "text/plain" {
        assert_eq!(expected, StatusCode::NOT_FOUND);
        assert!(bytes.as_ref() == b"Error processing request.");
        return Value::Null;
    }
    assert_eq!(
        parts.headers[header::CONTENT_TYPE],
        "application/json; charset=utf-8"
    );
    serde_json::from_slice(&bytes).unwrap()
}

fn client(path: &str, device: &str) -> Builder {
    Request::post(path).header(header::AUTHORIZATION,format!(r#"MediaBrowser DeviceId="{device}", Device="Screen {device}", Client="Projector", Version="1.2""#))
}

async fn login(app: &Router, name: &str, device: &str) -> String {
    let response = call(
        app,
        client("/Users/AuthenticateByName", device),
        None,
        Some(json!({"Username":name,"Pw":"fixture"})),
        StatusCode::OK,
    )
    .await;
    response["AccessToken"].as_str().unwrap().to_owned()
}

struct Fixture {
    app: Router,
    admin: String,
    viewer: String,
    user: Uuid,
}

impl Fixture {
    async fn new(pool: &PgPool) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let owner = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let user = accounts::create_user(pool, owner, "Lee", "fixture".into())
            .await
            .unwrap();
        let admin = login(&app, "Robin", "office").await;
        let viewer = login(&app, "Lee", "tv").await;
        Self {
            app,
            admin,
            viewer,
            user,
        }
    }

    async fn read(&self, path: &str) -> Value {
        call(
            &self.app,
            Request::get(path),
            Some(&self.admin),
            None,
            StatusCode::OK,
        )
        .await
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn device_list_matches_info_and_never_exposes_login_credentials(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let devices = f.read("/Devices").await;
    assert_eq!(devices["TotalRecordCount"], 2);
    assert_eq!(devices["StartIndex"], 0);
    let list = devices["Items"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    let tv = list.iter().find(|row| row["Id"] == "tv").unwrap();
    assert_eq!(tv["Name"], "Screen tv");
    assert_eq!(tv["AppName"], "Projector");
    assert_eq!(tv["AppVersion"], "1.2");
    assert_eq!(tv["LastUserName"], "Lee");
    assert_eq!(tv["LastUserId"], f.user.simple().to_string());
    assert!(tv["DateLastActivity"].as_str().unwrap().ends_with('Z'));
    assert_eq!(
        tv["Capabilities"],
        json!({"PlayableMediaTypes":[],"SupportedCommands":[],"SupportsMediaControl":false,"SupportsPersistentIdentifier":true})
    );
    let raw = devices.to_string();
    assert!(!raw.contains(&f.admin) && !raw.contains(&f.viewer) && !raw.contains("AccessToken"));
    assert!(tv.get("CustomName").is_none());
    assert!(tv == &f.read("/Devices/Info?id=tv").await);
    assert!(
        devices
            == f.read(&format!("/Devices?userId={}", f.user.simple()))
                .await
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn options_outlive_a_device_and_deletion_revokes_only_its_login(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let owner = Some(f.admin.as_str());
    let path = "/Devices/Options?id=tv";
    let info = "/Devices/Info?id=tv";
    let second = login(&f.app, "Lee", "phone").await;
    let problem = call(
        &f.app,
        Request::get(path),
        owner,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(problem["status"], 404);
    let set = async |body: Value| {
        call(
            &f.app,
            Request::post(path),
            owner,
            Some(body),
            StatusCode::NO_CONTENT,
        )
        .await
    };
    set(json!({"CustomName":"Den"})).await;
    let saved = f.read(path).await;
    assert_eq!(saved["CustomName"], "Den");
    assert_eq!(saved["DeviceId"], "tv");
    assert!(saved["Id"].as_i64().unwrap() > 0);
    let current = f.read(info).await;
    assert_eq!(current["Name"], "Screen tv");
    assert_eq!(current["CustomName"], "Den");
    assert!(
        f.read("/Devices/Info?id=phone")
            .await
            .get("CustomName")
            .is_none()
    );
    set(json!({})).await;
    assert_eq!(
        f.read(path).await,
        json!({"Id":saved["Id"],"DeviceId":"tv"})
    );
    assert!(f.read(info).await.get("CustomName").is_none());
    set(saved.clone()).await;
    let remove = async |expected| {
        call(
            &f.app,
            Request::delete("/Devices?id=tv"),
            owner,
            None,
            expected,
        )
        .await
    };
    remove(StatusCode::NO_CONTENT).await;
    call(
        &f.app,
        Request::get("/Users/Me"),
        Some(&f.viewer),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    call(
        &f.app,
        Request::get("/Users/Me"),
        Some(&second),
        None,
        StatusCode::OK,
    )
    .await;
    call(
        &f.app,
        Request::get(info),
        owner,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    let bad = remove(StatusCode::BAD_REQUEST).await;
    assert_eq!(bad["title"], "Bad Request");
    assert_eq!(f.read(path).await, saved);
    let again = call(
        &f.app,
        client("/Users/AuthenticateByName", "tv"),
        None,
        Some(json!({"Username":"Lee","Pw":"fixture"})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(again["SessionInfo"]["DeviceName"], "Den");
    assert_eq!(again["SessionInfo"]["HasCustomDeviceName"], true);
    assert_eq!(f.read(info).await["CustomName"], "Den");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn device_management_denies_unprivileged_requests_before_validation(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    for (actor, code) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(f.viewer.as_str()), StatusCode::FORBIDDEN),
    ] {
        for request in [
            Request::get("/Devices"),
            Request::get("/Devices/Info?id=tv"),
            Request::get("/Devices/Options"),
            Request::post("/Devices/Options?id=tv"),
            Request::delete("/Devices?id=tv"),
        ] {
            call(&f.app, request, actor, None, code).await;
        }
    }
    assert!(
        f.read("/Devices/Info?id=tv")
            .await
            .get("CustomName")
            .is_none()
    );
    assert_eq!(f.read("/Devices").await["TotalRecordCount"], 2);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn malformed_targets_never_change_a_device(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let owner = Some(f.admin.as_str());
    for req in [
        Request::get("/Devices/Info"),
        Request::get("/Devices/Options"),
        Request::post("/Devices/Options"),
    ] {
        let response = call(
            &f.app,
            req,
            owner,
            Some(json!({"CustomName":"unwanted"})),
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(
            response["errors"]["id"],
            json!(["The id field is required."])
        );
    }
    let missing = call(
        &f.app,
        Request::post("/Devices/Options?id=tv"),
        owner,
        Some(Value::Null),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(missing["errors"]["deviceOptions"].is_array());
    for path in ["/Devices", "/Devices?id=", "/Devices?id=tv&id=office"] {
        call(
            &f.app,
            Request::delete(path),
            owner,
            None,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let bad = call(
        &f.app,
        Request::get("/Devices?userId=wrong"),
        owner,
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        bad["errors"]["userId"],
        json!(["The value 'wrong' is not valid."])
    );
    call(
        &f.app,
        Request::get(format!("/Devices?userId={}", Uuid::from_u128(47))),
        owner,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(f.read("/Devices").await["TotalRecordCount"], 2);
    let saved = "/Devices/Options?id=future";
    call(
        &f.app,
        Request::post(saved),
        owner,
        Some(json!({"CustomName":"Other TV"})),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(f.read(saved).await["CustomName"], "Other TV");
    call(
        &f.app,
        Request::get("/Devices/Info?id=future"),
        owner,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    for invalid in [
        json!({"DeviceId":"future","CustomName":"Other"}),
        json!({"CustomName":"\u{0000}"}),
        json!({"CustomName":"x".repeat(257)}),
    ] {
        call(
            &f.app,
            Request::post("/Devices/Options?id=tv"),
            owner,
            Some(invalid),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    assert!(
        f.read("/Devices/Info?id=tv")
            .await
            .get("CustomName")
            .is_none()
    );
}
