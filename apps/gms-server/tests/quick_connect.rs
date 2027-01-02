// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local HTTP contracts for #47, based on the Jellyfin 12.4.0 OpenAPI and
//! an unmodified Jellyfin 12.4.0 server using synthetic accounts.
//! https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json
//! Device binding and single-use exchanges are additional GMS requirements.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header, request::Builder},
};
use gms_store::accounts;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const INITIATE: &str = "/QuickConnect/Initiate";
const CONNECT: &str = "/QuickConnect/Connect";
const AUTHORIZE: &str = "/QuickConnect/Authorize";
const EXCHANGE: &str = "/Users/AuthenticateWithQuickConnect";

fn client(device: &str) -> String {
    format!(
        r#"MediaBrowser Client="Fixture TV",Version="1.2",Device="Screen {device}",DeviceId="{device}""#
    )
}

fn device_post(path: &str, device: &str) -> Builder {
    Request::post(path).header(header::AUTHORIZATION, client(device))
}

enum Reply {
    Json,
    Missing(&'static str),
    Text(StatusCode),
    Empty(StatusCode),
}

// Keep credentials, response bodies and query parameters out of diagnostics.
async fn call(app: &Router, mut builder: Builder, data: Option<Value>, expected: Reply) -> Value {
    let body = if let Some(data) = data {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(data.to_string())
    } else {
        Body::empty()
    };
    let request = builder.body(body).unwrap();
    let path = request.uri().path().to_owned();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = match expected {
        Reply::Json => StatusCode::OK,
        Reply::Missing(_) => StatusCode::BAD_REQUEST,
        Reply::Text(code) | Reply::Empty(code) => code,
    };
    assert_eq!(response.status(), status, "{path}");
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 64 * 1024).await.unwrap();
    match expected {
        Reply::Empty(_) => assert!(bytes.is_empty(), "{path} expected no body"),
        Reply::Text(_) => {
            assert!(
                parts.headers[header::CONTENT_TYPE] == "text/plain",
                "{path}"
            );
            assert!(bytes.as_ref() == b"Error processing request.", "{path}");
        }
        Reply::Json | Reply::Missing(_) => {
            assert!(
                parts.headers[header::CONTENT_TYPE] == "application/json; charset=utf-8",
                "{path}"
            );
            let data: Value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| panic!("invalid JSON from {path}"));
            if let Reply::Missing(field) = expected {
                assert!(data["type"] == "https://tools.ietf.org/html/rfc9110#section-15.5.1");
                assert!(data["title"] == "One or more validation errors occurred.");
                assert!(data["status"] == 400);
                let errors = match field {
                    "request" => json!({
                        "": ["A non-empty request body is required."],
                        "request": ["The request field is required."]
                    }),
                    _ => json!({ (field): [format!("The {field} field is required.")] }),
                };
                assert!(data["errors"] == errors, "{path} expected {field} error");
            }
            return data;
        }
    }
    Value::Null
}

struct Controller {
    auth: String,
    user: Uuid,
    admin: Uuid,
    login: Value,
}

async fn controller(app: &Router, pool: &PgPool) -> Controller {
    let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let user = accounts::create_user(pool, admin, "Alex", "fixture".into())
        .await
        .unwrap();
    let login = call(
        app,
        device_post("/Users/AuthenticateByName", "controller"),
        Some(json!({"Username":"Alex","Pw":"fixture"})),
        Reply::Json,
    )
    .await;
    let token = login["AccessToken"].as_str().unwrap();
    let auth = format!(r#"MediaBrowser Token="{token}""#);
    Controller {
        auth,
        user,
        admin,
        login,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Challenge {
    authenticated: bool,
    secret: String,
    code: String,
    device_id: String,
    device_name: String,
    app_name: String,
    app_version: String,
    date_added: String,
}

impl Challenge {
    fn read(value: Value) -> Self {
        serde_json::from_value(value).unwrap_or_else(|_| panic!("invalid QuickConnectResult"))
    }

    async fn initiate(app: &Router, device: &str) -> Self {
        let value = call(app, device_post(INITIATE, device), None, Reply::Json).await;
        let result = Self::read(value);
        assert!(!result.authenticated);
        assert!(result.secret.len() == 64);
        assert!(result.code.len() == 6 && result.code.bytes().all(|b| b.is_ascii_digit()));
        assert!(result.app_name == "Fixture TV" && result.app_version == "1.2");
        assert!(result.device_id == device && result.device_name == format!("Screen {device}"));
        assert!(result.date_added.contains('T') && result.date_added.ends_with('Z'));
        result
    }

    async fn check(&self, app: &Router, approved: bool) {
        let poll = Request::get(format!("{CONNECT}?secret={}", self.secret));
        let current = Self::read(call(app, poll, None, Reply::Json).await);
        assert!(current.secret == self.secret && current.code == self.code);
        assert!(current.device_id == self.device_id && current.device_name == self.device_name);
        assert!(current.app_name == self.app_name && current.app_version == self.app_version);
        assert_eq!(current.authenticated, approved);
        if approved {
            assert!(
                current.date_added > self.date_added,
                "approval did not renew DateAdded"
            );
        } else {
            assert!(
                current.date_added == self.date_added,
                "poll changed DateAdded"
            );
        }
    }

    fn authorize(&self) -> Builder {
        Request::post(format!("{AUTHORIZE}?code={}", self.code))
    }

    async fn exchange(&self, app: &Router, device: &str, expected: Reply) -> Value {
        call(
            app,
            device_post(EXCHANGE, device),
            Some(json!({"Secret": self.secret})),
            expected,
        )
        .await
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn quick_connect_is_publicly_advertised(pool: PgPool) {
    let app = gms_server::router(pool).await.unwrap();
    let enabled = call(
        &app,
        Request::get("/QuickConnect/Enabled"),
        None,
        Reply::Json,
    )
    .await;
    assert!(enabled == true);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn pending_challenge_cannot_issue_a_login(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let challenge = Challenge::initiate(&app, "A").await;
    challenge
        .exchange(&app, "A", Reply::Text(StatusCode::NOT_FOUND))
        .await;
    challenge.check(&app, false).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_the_approved_device_can_exchange_once_for_the_controllers_account(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let controller = controller(&app, &pool).await;
    let a = Challenge::initiate(&app, "A").await;
    let b = Challenge::initiate(&app, "B").await;
    assert!(a.secret != b.secret && a.code != b.code);
    a.check(&app, false).await;
    let approve = a
        .authorize()
        .header(header::AUTHORIZATION, &controller.auth);
    assert!(call(&app, approve, None, Reply::Json).await == true);
    a.check(&app, true).await;
    b.check(&app, false).await;
    b.exchange(&app, "B", Reply::Text(StatusCode::NOT_FOUND))
        .await;
    a.exchange(&app, "B", Reply::Text(StatusCode::NOT_FOUND))
        .await;

    let login = a.exchange(&app, "A", Reply::Json).await;
    let id = controller.user.simple().to_string();
    assert!(login["User"]["Id"] == id && login["User"]["Name"] == "Alex");
    assert!(
        login["ServerId"]
            .as_str()
            .is_some_and(|s| Uuid::parse_str(s).is_ok())
    );
    assert!(login["ServerId"] == controller.login["ServerId"]);
    assert!(login["User"]["Policy"]["IsAdministrator"] == false);
    assert!(login["User"]["Policy"] == controller.login["User"]["Policy"]);
    let session = &login["SessionInfo"];
    assert!(
        session["Id"]
            .as_str()
            .is_some_and(|s| Uuid::parse_str(s).is_ok())
    );
    assert!(session["Id"] != controller.login["SessionInfo"]["Id"]);
    assert!(session["UserId"] == id && session["IsActive"] == true);
    assert!(session["DeviceId"] == "A" && session["DeviceName"] == "Screen A");
    assert!(session["Client"] == "Fixture TV" && session["ApplicationVersion"] == "1.2");
    // Both the controller's password login and the newly approved device
    // must keep their own application metadata after the request ends.
    let clients: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT d.external_id, s.app_name, s.app_version FROM sessions s
         JOIN devices d ON d.id=s.device_id WHERE s.user_id=$1 AND s.revoked_at IS NULL
         ORDER BY d.external_id COLLATE \"C\"",
    )
    .bind(controller.user)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        clients,
        [
            ("A".into(), "Fixture TV".into(), "1.2".into()),
            ("controller".into(), "Fixture TV".into(), "1.2".into()),
        ]
    );
    let token = login["AccessToken"].as_str().unwrap();
    assert!(!token.is_empty() && token != controller.login["AccessToken"]);
    a.exchange(&app, "A", Reply::Text(StatusCode::NOT_FOUND))
        .await;
    let me = |device, token| {
        Request::get("/Users/Me").header(
            header::AUTHORIZATION,
            format!(r#"{},Token="{token}""#, client(device)),
        )
    };
    call(
        &app,
        me("B", token),
        None,
        Reply::Empty(StatusCode::UNAUTHORIZED),
    )
    .await;
    let original = controller.login["AccessToken"].as_str().unwrap();
    for request in [me("A", token), me("controller", original)] {
        let profile = call(&app, request, None, Reply::Json).await;
        assert!(profile["Id"] == id && profile["Name"] == "Alex");
    }
    b.check(&app, false).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn anonymous_and_foreign_user_approval_leave_the_challenge_pending(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let controller = controller(&app, &pool).await;
    let challenge = Challenge::initiate(&app, "A").await;
    call(
        &app,
        challenge.authorize(),
        None,
        Reply::Empty(StatusCode::UNAUTHORIZED),
    )
    .await;
    challenge.check(&app, false).await;
    let spoof = Request::post(format!(
        "{AUTHORIZE}?code={}&userId={}",
        challenge.code,
        controller.admin.simple()
    ))
    .header(header::AUTHORIZATION, controller.auth);
    call(&app, spoof, None, Reply::Empty(StatusCode::FORBIDDEN)).await;
    challenge.check(&app, false).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn missing_client_details_and_required_fields_match_the_reference_errors(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let controller = controller(&app, &pool).await;
    call(
        &app,
        Request::post(INITIATE),
        None,
        Reply::Text(StatusCode::BAD_REQUEST),
    )
    .await;
    call(&app, Request::get(CONNECT), None, Reply::Missing("secret")).await;
    let approve = Request::post(AUTHORIZE).header(header::AUTHORIZATION, controller.auth);
    call(&app, approve, None, Reply::Missing("code")).await;
    let empty = device_post(EXCHANGE, "A").header(header::CONTENT_TYPE, "application/json");
    call(&app, empty, None, Reply::Missing("request")).await;
    call(
        &app,
        device_post(EXCHANGE, "A"),
        Some(json!({})),
        Reply::Missing("Secret"),
    )
    .await;
}
