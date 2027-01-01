// SPDX-License-Identifier: AGPL-3.0-or-later

//! #102, #48, #49. Jellyfin 12.4.0 GetKeys, CreateKey and RevokeKey.
//! https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json
//! The unmodified reference returned 401/403 without administrator access,
//! 204 for creation and repeated deletion, and errors.app for a missing name.
//! GMS additionally requires an operator key and disables response caching.

use std::sync::Arc;

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header, request::Builder},
};
use gms_store::{
    accounts,
    api_keys::{self, MasterKey},
    sessions::{self, Device},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

const KEYS: &str = "/Auth/Keys";
const CREATE: &str = "/Auth/Keys?app=isolated";
const UNKNOWN: &str = "/Auth/Keys/00000000000000000000000000000000";

async fn login(pool: &PgPool, name: &str) -> String {
    sessions::authenticate(
        pool,
        name,
        "fixture".into(),
        Device {
            id: name,
            name: "Screen",
        },
    )
    .await
    .unwrap()
    .token
}

async fn admin_and_user(pool: &PgPool) -> (String, String) {
    let actor = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    accounts::create_user(pool, actor, "Alex", "fixture".into())
        .await
        .unwrap();
    (login(pool, "Robin").await, login(pool, "Alex").await)
}

async fn request(
    app: &Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    expected: StatusCode,
) -> Value {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{token}""#),
        );
    }
    checked(app, request, expected).await
}

async fn checked(app: &Router, request: Builder, expected: StatusCode) -> Value {
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    if matches!(expected, StatusCode::OK | StatusCode::BAD_REQUEST) {
        assert_eq!(
            parts.headers[header::CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
        serde_json::from_slice(&bytes).unwrap()
    } else {
        assert!(bytes.is_empty());
        Value::Null
    }
}

// #53. Bazarr 1.6.3 probes Jellyfin 12.4.0 GetSystemInfo with its full
// MediaBrowser header. GMS exposes only the public server identity.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn bazarr_system_info_checks_the_key_and_returns_only_public_fields(pool: PgPool) {
    const INFO: &str = "/System/Info";
    let base = gms_server::router(pool.clone()).await.unwrap();
    let app = base
        .clone()
        .layer(Extension(Arc::new(MasterKey::new([45; 32]))));
    let (admin, user) = admin_and_user(&pool).await;
    let auth = Some(admin.as_str());
    request(&app, Method::POST, CREATE, auth, StatusCode::NO_CONTENT).await;
    let list = request(&app, Method::GET, KEYS, auth, StatusCode::OK).await;
    let key = list["Items"][0]["AccessToken"].as_str().unwrap();
    let bazarr = || {
        Request::get(INFO).header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Client="Bazarr", Version="1.6.3", Device="Fixture", DeviceId="sample", Token="{key}""#),
        )
    };
    let expected = json!({
        "Id": gms_store::initialize(&pool).await.unwrap().simple().to_string(),
        "ServerName": "Géhri Media Server",
        "ProductName": "Géhri Media Server",
        "Version": "12.4.0",
        "OperatingSystem": "",
        "StartupWizardCompleted": false
    });
    assert!(checked(&app, bazarr(), StatusCode::OK).await == expected);
    for (router, token) in [(&base, admin.as_str()), (&app, user.as_str())] {
        assert!(request(router, Method::GET, INFO, Some(token), StatusCode::OK).await == expected);
    }
    for token in [None, Some("invalid")] {
        request(&app, Method::GET, INFO, token, StatusCode::UNAUTHORIZED).await;
    }
    checked(&base, bazarr(), StatusCode::UNAUTHORIZED).await;
    checked(
        &app,
        bazarr().header("X-MediaBrowser-Token", "conflict"),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    request(
        &app,
        Method::DELETE,
        &format!("{KEYS}/{key}"),
        auth,
        StatusCode::NO_CONTENT,
    )
    .await;
    checked(&app, bazarr(), StatusCode::UNAUTHORIZED).await;
    sessions::logout(&pool, &admin, None).await.unwrap();
    request(&app, Method::GET, INFO, auth, StatusCode::UNAUTHORIZED).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn access_is_checked_before_disclosing_the_missing_operator_key(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let (admin, user) = admin_and_user(&pool).await;
    for (method, path) in [
        (Method::GET, KEYS),
        (Method::POST, CREATE),
        (Method::DELETE, UNKNOWN),
    ] {
        request(&app, method.clone(), path, None, StatusCode::UNAUTHORIZED).await;
        request(
            &app,
            method.clone(),
            path,
            Some(&user),
            StatusCode::FORBIDDEN,
        )
        .await;
        request(
            &app,
            method,
            path,
            Some(&admin),
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn admin_can_create_list_and_revoke_only_the_chosen_key(pool: PgPool) {
    let master = Arc::new(MasterKey::new([67; 32]));
    let base = gms_server::router(pool.clone()).await.unwrap();
    let app = base.clone().layer(Extension(master.clone()));
    let (admin, user) = admin_and_user(&pool).await;
    let auth = Some(admin.as_str());
    let empty = request(&app, Method::GET, KEYS, auth, StatusCode::OK).await;
    assert_eq!(empty["TotalRecordCount"], 0);
    assert_eq!(empty["StartIndex"], 0);
    assert!(empty["Items"].as_array().unwrap().is_empty());
    request(&app, Method::POST, CREATE, auth, StatusCode::NO_CONTENT).await;
    let wrong_key = base.layer(Extension(Arc::new(MasterKey::new([68; 32]))));
    request(
        &wrong_key,
        Method::GET,
        KEYS,
        auth,
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    let list = request(&app, Method::GET, KEYS, auth, StatusCode::OK).await;
    assert_eq!(list["StartIndex"], 0);
    assert_eq!(list["TotalRecordCount"], 1);
    assert_eq!(list["Items"].as_array().unwrap().len(), 1);
    let key = &list["Items"][0];
    assert!(key["Id"].is_i64());
    assert_eq!(key["AppName"], "isolated");
    for field in ["AppVersion", "DeviceId", "DeviceName"] {
        assert_eq!(key[field], "");
    }
    assert_eq!(key["IsActive"], false);
    assert_eq!(key["UserId"], "00000000000000000000000000000000");
    for field in ["DateCreated", "DateLastActivity"] {
        let date = key[field].as_str().unwrap();
        assert!(date.contains('T') && date.ends_with('Z'));
    }
    let token = key["AccessToken"].as_str().unwrap();
    assert_eq!(token.len(), 32);
    assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
    let delete = format!("{KEYS}/{token}");
    for (method, path) in [
        (Method::GET, KEYS),
        (Method::POST, CREATE),
        (Method::DELETE, delete.as_str()),
    ] {
        request(
            &app,
            method.clone(),
            path,
            Some(token),
            StatusCode::UNAUTHORIZED,
        )
        .await;
        request(&app, method, path, Some(&user), StatusCode::FORBIDDEN).await;
    }
    request(
        &app,
        Method::GET,
        &format!("{KEYS}?api_key={token}"),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    for unknown in [UNKNOWN, "/Auth/Keys/unknown"] {
        request(&app, Method::DELETE, unknown, auth, StatusCode::NO_CONTENT).await;
    }
    assert!(api_keys::authenticate(&pool, &master, token).await.unwrap());
    request(
        &app,
        Method::POST,
        "/Auth/Keys?App=Second%20App",
        auth,
        StatusCode::NO_CONTENT,
    )
    .await;
    for _ in 0..2 {
        request(&app, Method::DELETE, &delete, auth, StatusCode::NO_CONTENT).await;
    }
    assert!(!api_keys::authenticate(&pool, &master, token).await.unwrap());
    let remaining = request(&app, Method::GET, KEYS, auth, StatusCode::OK).await;
    assert_eq!(remaining["TotalRecordCount"], 1);
    assert_eq!(remaining["Items"][0]["AppName"], "Second App");
    sessions::logout(&pool, &admin, None).await.unwrap();
    request(&app, Method::GET, KEYS, auth, StatusCode::UNAUTHORIZED).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn missing_or_blank_app_requires_auth_and_does_not_create_a_key(pool: PgPool) {
    let app = gms_server::router(pool.clone())
        .await
        .unwrap()
        .layer(Extension(Arc::new(MasterKey::new([82; 32]))));
    accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let admin = login(&pool, "Robin").await;
    request(&app, Method::POST, KEYS, None, StatusCode::UNAUTHORIZED).await;
    for path in [KEYS, "/Auth/Keys?app=", "/Auth/Keys?app=%20"] {
        let error = request(
            &app,
            Method::POST,
            path,
            Some(&admin),
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(error["status"], 400);
        assert_eq!(
            error["errors"]["app"],
            json!(["The app field is required."])
        );
    }
    let list = request(&app, Method::GET, KEYS, Some(&admin), StatusCode::OK).await;
    assert_eq!(list["TotalRecordCount"], 0);
}

// Jellyfin 12.4.0, initialized server. A second administrator is still
// elevated. A regular authenticated account gets 403, even with a grant.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn virtual_folders_are_administrative_for_user_sessions(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let (admin, user) = admin_and_user(&pool).await;
    let library: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Films','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let id = async |name: &str| {
        sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM users WHERE username=$1")
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    accounts::set_grant(&pool, id("Robin").await, id("Alex").await, library, true)
        .await
        .unwrap();
    let path = "/Library/VirtualFolders";
    request(&app, Method::GET, path, Some(&user), StatusCode::FORBIDDEN).await;
    let result = request(&app, Method::GET, path, Some(&admin), StatusCode::OK).await;
    assert_eq!(result[0]["ItemId"], library.simple().to_string());
    assert_eq!(result[0]["Locations"], json!([]));
}
