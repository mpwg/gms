// SPDX-License-Identifier: AGPL-3.0-or-later

//! #102, #45. CreateUserByName and UserDto in Jellyfin OpenAPI 12.4.0
//! (https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json).
//! Jellyfin 12.4.0 returned a user without activity dates, empty 401/403
//! responses, a plain-text duplicate error, and JSON for a missing name.
//! GMS requires a local password before login and starts with no grants.

#[path = "new_user/password.rs"]
mod password;
#[path = "new_user/profile.rs"]
mod profile;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use gms_store::{
    accounts, activation,
    sessions::{self, Device, Login},
    startup,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const NEW: &str = "/Users/New";
const JSON: &str = "application/json";
const JSON_UTF8: &str = "application/json; charset=utf-8";
const CLIENT: &str = r#"MediaBrowser DeviceId="tablet", Device="Screen""#;

async fn request(
    app: &Router,
    path: &str,
    auth: Option<&str>,
    content_type: &str,
    body: impl ToString,
    expected: StatusCode,
) -> Value {
    let mut request = Request::post(path).header(header::CONTENT_TYPE, content_type);
    if let Some(auth) = auth {
        request = request.header(header::AUTHORIZATION, auth);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "POST {path}");
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    if bytes.is_empty() {
        return Value::Null;
    }
    if parts.headers[header::CONTENT_TYPE] == "text/plain" {
        assert!(
            matches!(expected, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND)
                || path == "/Users/AuthenticateByName"
        );
        return Value::String(String::from_utf8(bytes.to_vec()).unwrap());
    }
    assert_eq!(parts.headers[header::CONTENT_TYPE], JSON_UTF8);
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    if path == "/Users" && expected == StatusCode::BAD_REQUEST {
        assert!(value.is_object());
    }
    value
}

async fn login(app: &Router, name: &str, password: &str, status: StatusCode) -> Value {
    request(
        app,
        "/Users/AuthenticateByName",
        Some(CLIENT),
        JSON,
        json!({"Username":name, "Pw":password}),
        status,
    )
    .await
}

struct Admin {
    app: Router,
    id: Uuid,
    auth: String,
}

impl Admin {
    async fn new(pool: &PgPool) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let id = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let Login { token, .. } = sessions::authenticate(
            pool,
            "Robin",
            "fixture".into(),
            Device {
                id: "admin",
                name: "Screen",
            },
        )
        .await
        .unwrap();
        Self {
            app,
            id,
            auth: format!(r#"MediaBrowser Token="{token}""#),
        }
    }

    async fn create(&self, body: Value, expected: StatusCode) -> Value {
        request(&self.app, NEW, Some(&self.auth), JSON, body, expected).await
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn omitted_or_null_password_requires_activation_before_login(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let server = startup::settings(&pool).await.unwrap().id;
    for (name, body) in [
        ("Onboarding", json!({"Name":"Onboarding"})),
        ("Alex", json!({"name":" Alex ", "password":null})),
    ] {
        let dto = admin.create(body, StatusCode::OK).await;
        let user = Uuid::parse_str(dto["Id"].as_str().unwrap()).unwrap();
        assert_eq!(dto["Id"], user.simple().to_string());
        assert_ne!(user, admin.id);
        assert_eq!(dto["Name"], name);
        assert_eq!(dto["ServerId"], server.simple().to_string());
        for field in [
            "HasPassword",
            "HasConfiguredPassword",
            "HasConfiguredEasyPassword",
            "EnableAutoLogin",
        ] {
            assert_eq!(dto[field], false, "{field}");
        }
        for field in [
            "LastActivityDate",
            "LastLoginDate",
            "Password",
            "AccessToken",
        ] {
            assert!(dto.get(field).is_none(), "{field}");
        }
        assert_eq!(dto["Configuration"]["SubtitleMode"], "Default");
        assert_eq!(dto["Policy"]["IsAdministrator"], false);
        assert_eq!(dto["Policy"]["IsDisabled"], false);
        assert_eq!(dto["Policy"]["EnableAllFolders"], false);
        assert_eq!(dto["Policy"]["EnabledFolders"], json!([]));
        login(&admin.app, name, "", StatusCode::UNAUTHORIZED).await;
        let token = activation::issue(&pool, admin.id, user).await.unwrap();
        activation::redeem(&pool, &token, "selected".into())
            .await
            .unwrap();
        let authenticated = login(&admin.app, name, "selected", StatusCode::OK).await;
        let profile = &authenticated["User"];
        assert_eq!(profile["Id"], dto["Id"]);
        assert_eq!(profile["HasPassword"], true);
        assert_eq!(profile["Policy"], dto["Policy"]);
        assert_eq!(profile["Configuration"], dto["Configuration"]);
        assert!(profile["LastActivityDate"].is_string());
        assert!(profile["LastLoginDate"].is_string());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn explicit_password_works_without_returning_secrets_or_creating_a_session(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    for (name, content_type) in [
        ("Alex", JSON),
        ("Lee", "text/json"),
        ("Morgan", "application/vnd.gms+json"),
    ] {
        let password = "private fixture";
        let dto = request(
            &admin.app,
            NEW,
            Some(&admin.auth),
            content_type,
            json!({"Name":name, "Password":password}),
            StatusCode::OK,
        )
        .await;
        assert_eq!(dto["HasPassword"], true);
        assert_eq!(dto["HasConfiguredPassword"], true);
        assert!(!dto.to_string().contains(password));
        assert!(dto.get("AccessToken").is_none());
        assert!(dto.get("LastLoginDate").is_none());
        let user = Uuid::parse_str(dto["Id"].as_str().unwrap()).unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE user_id=$1")
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        let authenticated = login(&admin.app, name, password, StatusCode::OK).await;
        assert_eq!(authenticated["User"]["Id"], dto["Id"]);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_administrators_can_create_users_or_see_validation_errors(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    accounts::create_user(&pool, admin.id, "Lee", "fixture".into())
        .await
        .unwrap();
    let login = login(&admin.app, "Lee", "fixture", StatusCode::OK).await;
    let header = format!(
        r#"MediaBrowser Token="{}""#,
        login["AccessToken"].as_str().unwrap()
    );
    for (auth, status) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(header.as_str()), StatusCode::FORBIDDEN),
    ] {
        for body in [json!({"Name":"Alex"}), json!({})] {
            let result = request(&admin.app, NEW, auth, JSON, body, status).await;
            assert!(result.is_null());
        }
    }
    admin.create(json!({"Name":"Alex"}), StatusCode::OK).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_input_and_duplicates_do_not_create_or_modify_accounts(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let missing = admin
        .create(
            json!({"Password":"private fixture"}),
            StatusCode::BAD_REQUEST,
        )
        .await;
    assert_eq!(missing["status"], 400);
    assert!(missing["errors"]["$"].is_array());
    assert!(missing["errors"]["request"].is_array());
    assert!(!missing.to_string().contains("private fixture"));
    for body in [
        json!({"Name":null}),
        json!({"Name":"  "}),
        json!({"Name":"Alex","Password":""}),
        json!({"Name":"Alex","Password":42}),
        json!({"Name":"Alex","IsAdministrator":true}),
        json!(["Alex", "private fixture"]),
    ] {
        admin.create(body, StatusCode::BAD_REQUEST).await;
    }
    admin.create(json!({"Name":"Alex"}), StatusCode::OK).await;
    let response = admin
        .create(
            json!({"Name":" ALEX ", "Password":"private fixture"}),
            StatusCode::BAD_REQUEST,
        )
        .await;
    assert!(response.is_string());
    assert!(!response.to_string().contains("private fixture"));
    login(
        &admin.app,
        "Alex",
        "private fixture",
        StatusCode::UNAUTHORIZED,
    )
    .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn malformed_or_ambiguous_request_bodies_never_set_a_password(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    for body in [
        r#"{"Name":"Alex","Password":"private fixture","Password":null}"#,
        r#"{"Name":"Alex","name":"Lee"}"#,
        r#"{"Name":"Alex","Password":"private fixture""#,
        "",
    ] {
        let error = request(
            &admin.app,
            NEW,
            Some(&admin.auth),
            JSON,
            body,
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(error["status"], 400);
        assert!(!error.to_string().contains("private fixture"));
    }
    request(
        &admin.app,
        NEW,
        Some(&admin.auth),
        "text/plain",
        json!({"Name":"Alex"}),
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
    )
    .await;
    admin.create(json!({"Name":"Alex"}), StatusCode::OK).await;
}
