// SPDX-License-Identifier: AGPL-3.0-or-later

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(header) = auth {
        builder = builder.header("authorization", header);
    }
    let body = if let Some(data) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(data.to_string())
    } else {
        Body::empty()
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let plain_text = response
        .headers()
        .get("content-type")
        .is_some_and(|v| v == "text/plain");
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        if bytes.is_empty() {
            Value::Null
        } else if plain_text {
            Value::String(String::from_utf8(bytes.to_vec()).unwrap())
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
    )
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn public_info_matches_persistent_server_before_and_after_setup(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let (status, before) = request(&app, "GET", "/System/Info/Public", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before["StartupWizardCompleted"], false);
    let server = gms_store::initialize(&pool).await.unwrap();
    assert_eq!(before["Id"], server.simple().to_string());
    assert!(Uuid::parse_str(before["Id"].as_str().unwrap()).is_ok());
    let (status, _) = request(
        &app,
        "POST",
        "/Startup/User",
        None,
        Some(json!({"Name":"Robin","Password":"local test"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = request(&app, "POST", "/Startup/Complete", None, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let restarted = gms_server::router(pool.clone()).await.unwrap();
    let (status, after) = request(&restarted, "GET", "/System/Info/Public", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after["Id"], before["Id"]);
    assert_eq!(after["StartupWizardCompleted"], true);
    let (status, _) = request(
        &restarted,
        "POST",
        "/Startup/User",
        None,
        Some(json!({"Name":"Second","Password":"other"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM users")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn wizard_stores_config_and_locks_all_anonymous_writes(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let config = json!({
        "ServerName":"Fixture",
        "UICulture":"de-CH",
        "MetadataCountryCode":"CH",
        "PreferredMetadataLanguage":"de"
    });
    let remote = json!({"EnableRemoteAccess":false});
    for (path, body) in [
        ("/Startup/Configuration", config.clone()),
        ("/Startup/RemoteAccess", remote.clone()),
    ] {
        let (status, _) = request(&app, "POST", path, None, Some(body)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let (_, response) = request(&app, "GET", "/Startup/Configuration", None, None).await;
    assert_eq!(response, config);
    let (_, public) = request(&app, "GET", "/System/Info/Public", None, None).await;
    assert_eq!(public["ServerName"], "Fixture");
    for path in ["/Startup/User", "/Startup/FirstUser"] {
        let (status, first) = request(&app, "GET", path, None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(first["Password"].is_null());
    }
    let (_, _) = request(
        &app,
        "POST",
        "/Startup/User",
        None,
        Some(json!({"Name":"Robin","Password":"local test"})),
    )
    .await;
    let (status, _) = request(&app, "POST", "/Startup/Complete", None, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    for path in [
        "/Startup/User",
        "/Startup/FirstUser",
        "/Startup/Configuration",
    ] {
        let (status, _) = request(&app, "GET", path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
    for (path, body) in [
        (
            "/Startup/Configuration",
            Some(json!({"ServerName":"Changed"})),
        ),
        ("/Startup/RemoteAccess", Some(remote)),
        ("/Startup/Complete", None),
    ] {
        let (status, _) = request(&app, "POST", path, None, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
    let (_, public) = request(&app, "GET", "/System/Info/Public", None, None).await;
    assert_eq!(public["ServerName"], "Fixture");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_setup_input_cannot_lock_out_the_first_user(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    for (path, body) in [
        ("/Startup/User", json!({})),
        ("/Startup/User", json!({"Name":"Robin","Password":""})),
        ("/Startup/User", json!({"Name":"  ","Password":"pw"})),
        ("/Startup/RemoteAccess", Value::Null),
        ("/Startup/Configuration", Value::Null),
    ] {
        let (status, _) = request(&app, "POST", path, None, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
    }
    assert!(!gms_store::accounts::configured(&pool).await.unwrap());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn legacy_wizard_defaults_and_validation_follow_jellyfin_12_4(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    assert_eq!(
        request(&app, "POST", "/Startup/User", None, Some(json!({}))).await,
        (StatusCode::BAD_REQUEST, json!("Password must not be empty"))
    );
    assert_eq!(
        request(
            &app,
            "POST",
            "/Startup/Configuration",
            None,
            Some(json!({"ServerName":7}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(&app, "GET", "/Startup/Configuration", None, None)
            .await
            .1,
        json!({"ServerName":"7","UICulture":"","PreferredMetadataLanguage":"","MetadataCountryCode":""})
    );
    assert_eq!(
        request(&app, "POST", "/Startup/RemoteAccess", None, Some(json!({})))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT remote_access FROM server_identity")
            .fetch_one(&pool)
            .await
            .unwrap()
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn login_errors_match_observed_status_and_plain_text(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    gms_store::accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    for (header, body, expected) in [
        (None, json!({"Username":"Robin","Pw":"fixture"}), 400),
        (Some(CLIENT), json!({}), 400),
        (Some(CLIENT), json!({"Username":"Robin","Pw":"bad"}), 401),
    ] {
        let response = request(
            &app,
            "POST",
            "/Users/AuthenticateByName",
            header,
            Some(body),
        )
        .await;
        assert_eq!(response.0, expected);
        assert_eq!(response.1, "Error processing request.");
    }
}

const CLIENT: &str =
    r#"MediaBrowser Client="Fixture", Device="Tablet", DeviceId="sample-1", Version="1.0""#;

async fn login(app: &Router, username: &str, pw: &str) -> (StatusCode, Value) {
    request(
        app,
        "POST",
        "/Users/AuthenticateByName",
        Some(CLIENT),
        Some(json!({"Username":username,"Pw":pw})),
    )
    .await
}

fn authorized(login: &Value) -> String {
    let token = login["AccessToken"]
        .as_str()
        .expect("expected an access token");
    format!(r#"{CLIENT}, Token="{token}""#)
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn device_login_profile_and_logout(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let user = gms_store::accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let (status, data) = login(&app, "robin", "fixture").await;
    assert_eq!(status, StatusCode::OK);
    let auth = authorized(&data);
    assert_eq!(data["User"]["Id"], user.simple().to_string());
    assert_eq!(data["SessionInfo"]["DeviceId"], "sample-1");
    assert_eq!(data["SessionInfo"]["DeviceName"], "Tablet");
    assert_eq!(data["SessionInfo"]["UserId"], data["User"]["Id"]);
    assert_eq!(data["SessionInfo"]["PlayState"]["IsPaused"], false);
    assert_eq!(
        data["SessionInfo"]["Capabilities"]["SupportsPersistentIdentifier"],
        true
    );
    assert_eq!(data["SessionInfo"]["NowPlayingQueue"], json!([]));
    assert_eq!(data["SessionInfo"]["SupportedCommands"], json!([]));
    assert_eq!(data["ServerId"], data["User"]["ServerId"]);
    let (status, profile) = request(&app, "GET", "/Users/Me", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(profile["Id"], data["User"]["Id"]);
    assert_eq!(profile["Policy"]["IsAdministrator"], true);
    assert_eq!(profile["Configuration"]["SubtitleMode"], "Default");
    assert_eq!(profile["Configuration"]["PlayDefaultAudioTrack"], true);
    assert_eq!(profile["Configuration"]["EnableNextEpisodeAutoPlay"], true);
    assert_eq!(profile["Configuration"], data["User"]["Configuration"]);
    for field in ["LastActivityDate", "LastLoginDate"] {
        let date = profile[field]
            .as_str()
            .expect("expected an account timestamp");
        assert!(date.contains('T') && date.ends_with('Z'));
        assert_eq!(date, data["User"][field]);
    }
    assert!(profile.get("Password").is_none());
    assert!(profile.get("AccessToken").is_none());
    let wrong = auth.replace("sample-1", "sample-2");
    for header in [Some(wrong.as_str()), None] {
        assert_eq!(
            request(&app, "GET", "/Users/Me", header, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request(&app, "POST", "/Sessions/Logout", header, None)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        request(&app, "POST", "/Sessions/Logout", Some(&auth), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(&app, "GET", "/Users/Me", Some(&auth), None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&app, "POST", "/Sessions/Logout", Some(&auth), None).await,
        (StatusCode::UNAUTHORIZED, Value::Null)
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn login_denies_bad_password_or_disabled_account(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let admin = gms_store::accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let user = gms_store::accounts::create_user(&pool, admin, "Lee", "fixture".into())
        .await
        .unwrap();
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    for (name, pw, expected) in [
        ("Robin", "incorrect", StatusCode::UNAUTHORIZED),
        ("Lee", "fixture", StatusCode::FORBIDDEN),
        ("Lee", "incorrect", StatusCode::UNAUTHORIZED),
        ("Other", "fixture", StatusCode::UNAUTHORIZED),
    ] {
        let (status, response) = login(&app, name, pw).await;
        assert_eq!(status, expected);
        assert_eq!(response, "Error processing request.");
        assert!(response.get("AccessToken").is_none());
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn profile_rejects_expired_and_revoked_sessions(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let admin = gms_store::accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let expired = authorized(&login(&app, "Robin", "fixture").await.1);
    sqlx::query(
        "UPDATE sessions SET created_at=now()-interval '2 days',expires_at=now()-interval '1 day'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let login = login(&app, "Robin", "fixture").await.1;
    let session = Uuid::parse_str(login["SessionInfo"]["Id"].as_str().unwrap()).unwrap();
    gms_store::sessions::revoke(&pool, admin, session)
        .await
        .unwrap();
    for auth in [expired, authorized(&login)] {
        assert_eq!(
            request(&app, "GET", "/Users/Me", Some(&auth), None).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn json_responses_include_the_reference_charset(pool: PgPool) {
    let app = gms_server::router(pool).await.unwrap();
    let request = Request::get("/System/Info/Public")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(
        response.headers()["content-type"],
        "application/json; charset=utf-8"
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn configured_wizard_routes_follow_the_observed_privilege_matrix(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let admin = gms_store::accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    gms_store::startup::finish(&pool, None).await.unwrap();
    gms_store::accounts::create_user(&pool, admin, "Lee", "fixture".into())
        .await
        .unwrap();
    let privileged = authorized(&login(&app, "Robin", "fixture").await.1);
    let viewer = authorized(&login(&app, "Lee", "fixture").await.1);
    let config = json!({"ServerName":"New Title","UICulture":"en-US","PreferredMetadataLanguage":"en","MetadataCountryCode":"US"});
    for (method, path, input, expected) in [
        ("POST", "/Startup/Configuration", Some(config.clone()), 204),
        ("GET", "/Startup/Configuration", None, 200),
        (
            "POST",
            "/Startup/RemoteAccess",
            Some(json!({"EnableRemoteAccess":false})),
            204,
        ),
        ("GET", "/Startup/User", None, 200),
        ("GET", "/Startup/FirstUser", None, 200),
        ("POST", "/Startup/User", Some(json!({})), 403),
        ("POST", "/Startup/Complete", None, 204),
    ] {
        for (credentials, status) in [
            (Some(privileged.as_str()), expected),
            (Some(viewer.as_str()), 403),
            (None, 401),
        ] {
            let (got, data) = request(&app, method, path, credentials, input.clone()).await;
            assert_eq!(got.as_u16(), status, "{method} {path}");
            if got == StatusCode::OK {
                if path.ends_with("Configuration") {
                    assert_eq!(data, config);
                } else {
                    assert_eq!(data, json!({"Name":"Robin"}));
                }
            }
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn completed_wizard_rejects_missing_dtos_with_validation_details(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    gms_store::accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    gms_store::startup::finish(&pool, None).await.unwrap();
    let admin = authorized(&login(&app, "Robin", "fixture").await.1);
    for (path, field) in [
        ("/Startup/Configuration", "startupConfiguration"),
        ("/Startup/RemoteAccess", "startupRemoteAccessDto"),
    ] {
        let (status, data) = request(&app, "POST", path, Some(&admin), Some(Value::Null)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(data["status"], 400);
        assert_eq!(
            data["errors"][field][0],
            format!("The {field} field is required.")
        );
    }
}
