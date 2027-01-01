// SPDX-License-Identifier: AGPL-3.0-or-later

//! #13. GMS administrative limits apply to an account, independently
//! of the number of sessions or other users' limits.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use gms_store::{
    accounts::{self, Role},
    limits::{self, Limits},
    sessions::{self, Device, Login},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const RESTRICTED: &str = r#"{"MaxStreams":2,"RemoteBitrate":5000000000}"#;

fn path(user: Uuid) -> String {
    format!("/Admin/Users/{}/StreamingLimits", user.simple())
}

async fn login(pool: &PgPool, name: &str) -> Login {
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
}

async fn setup(pool: &PgPool) -> (Router, Login, Login) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let actor = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    accounts::create_user(pool, actor, "Alex", "fixture".into())
        .await
        .unwrap();
    (app, login(pool, "Robin").await, login(pool, "Alex").await)
}

async fn request(
    app: &Router,
    token: Option<&str>,
    path: &str,
    put: Option<&str>,
    expected: StatusCode,
) -> Value {
    let mut request = match put {
        Some(body) => Request::put(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_owned())),
        None => Request::get(path).body(Body::empty()),
    }
    .unwrap();
    if let Some(token) = token {
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{token}""#).parse().unwrap(),
        );
    }
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), expected);
    let (parts, body) = response.into_parts();
    assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(body, 1024).await.unwrap();
    if expected == StatusCode::OK {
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

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_full_replacement_changes_only_the_chosen_account_and_can_restore_defaults(pool: PgPool) {
    let (app, admin, user) = setup(&pool).await;
    let auth = Some(admin.token.as_str());
    let target = path(user.session.user_id);
    let own = path(admin.session.user_id);
    let read = async |url: &str| request(&app, auth, url, None, StatusCode::OK).await;
    let write = async |url: &str, data: &str| {
        request(&app, auth, url, Some(data), StatusCode::NO_CONTENT).await;
    };
    let unlimited = json!({"MaxStreams":null,"RemoteBitrate":null});
    assert_eq!(read(&target).await, unlimited);
    write(&target, RESTRICTED).await;
    assert_eq!(
        read(&target).await,
        json!({"MaxStreams":2,"RemoteBitrate":5000000000_i64})
    );
    assert_eq!(
        limits::get(&pool, user.session.user_id).await.unwrap(),
        Some(Limits {
            max_streams: Some(2),
            remote_bitrate: Some(5_000_000_000)
        })
    );
    assert_eq!(read(&own).await, unlimited);
    write(&own, r#"{"MaxStreams":null,"RemoteBitrate":1}"#).await;
    write(&target, r#"{"MaxStreams":1,"RemoteBitrate":null}"#).await;
    assert_eq!(
        read(&target).await,
        json!({"MaxStreams":1,"RemoteBitrate":null})
    );
    write(&target, &unlimited.to_string()).await;
    assert_eq!(read(&target).await, unlimited);
    assert_eq!(
        read(&own).await,
        json!({"MaxStreams":null,"RemoteBitrate":1})
    );
    assert_eq!(
        sessions::resolve(&pool, &user.token, None)
            .await
            .unwrap()
            .role,
        Role::User
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn missing_duplicate_unknown_and_out_of_range_fields_preserve_both_limits(pool: PgPool) {
    let (app, admin, user) = setup(&pool).await;
    let auth = Some(admin.token.as_str());
    let target = path(user.session.user_id);
    request(
        &app,
        auth,
        &target,
        Some(RESTRICTED),
        StatusCode::NO_CONTENT,
    )
    .await;
    for data in [
        "",
        "{}",
        "[1,null]",
        r#"{"MaxStreams":null}"#,
        r#"{"RemoteBitrate":null}"#,
        r#"{"MaxStreams":null,"RemoteBitrate":null,"IsAdministrator":true}"#,
        r#"{"MaxStreams":null,"RemoteBitrate":null,"RemoteBitrate":1}"#,
        r#"{"maxStreams":1,"RemoteBitrate":null}"#,
        r#"{"MaxStreams":0,"RemoteBitrate":null}"#,
        r#"{"MaxStreams":-1,"RemoteBitrate":null}"#,
        r#"{"MaxStreams":null,"RemoteBitrate":0}"#,
        r#"{"MaxStreams":null,"RemoteBitrate":-1}"#,
        r#"{"MaxStreams":2147483648,"RemoteBitrate":null}"#,
        r#"{"MaxStreams":null,"RemoteBitrate":9223372036854775808}"#,
        r#"{"MaxStreams":"1","RemoteBitrate":null}"#,
        r#"{"MaxStreams":null,"RemoteBitrate":1.5}"#,
    ] {
        request(&app, auth, &target, Some(data), StatusCode::BAD_REQUEST).await;
    }
    assert_eq!(
        request(&app, auth, &target, None, StatusCode::OK).await,
        json!({"MaxStreams":2,"RemoteBitrate":5000000000_i64})
    );
    for put in [None, Some(RESTRICTED)] {
        request(&app, auth, &path(Uuid::nil()), put, StatusCode::NOT_FOUND).await;
        request(
            &app,
            auth,
            "/Admin/Users/invalid/StreamingLimits",
            put,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn an_active_admin_session_is_required_before_validating_or_reading_limits(pool: PgPool) {
    let (app, admin, user) = setup(&pool).await;
    let target = path(user.session.user_id);
    let denied = async |token: Option<&str>, expected: StatusCode| {
        for put in [None, Some(RESTRICTED)] {
            request(&app, token, &target, put, expected).await;
        }
        request(
            &app,
            token,
            "/Admin/Users/invalid/StreamingLimits",
            Some("{}"),
            expected,
        )
        .await;
    };
    denied(None, StatusCode::UNAUTHORIZED).await;
    denied(Some(&user.token), StatusCode::FORBIDDEN).await;
    sessions::logout(&pool, &admin.token, None).await.unwrap();
    denied(Some(&admin.token), StatusCode::UNAUTHORIZED).await;
    let admin = login(&pool, "Robin").await;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(admin.session.user_id)
        .execute(&pool)
        .await
        .unwrap();
    denied(Some(&admin.token), StatusCode::UNAUTHORIZED).await;
    assert_eq!(
        limits::get(&pool, user.session.user_id).await.unwrap(),
        Some(Limits::default())
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn writes_recheck_session_and_current_role_inside_the_transaction(pool: PgPool) {
    let (_, admin, user) = setup(&pool).await;
    let target = user.session.user_id;
    let update = Limits {
        max_streams: Some(3),
        remote_bitrate: None,
    };
    sessions::logout(&pool, &admin.token, None).await.unwrap();
    assert!(matches!(
        limits::set(&pool, &admin.session, target, update).await,
        Err(limits::Error::Unauthorized)
    ));
    let admin = login(&pool, "Robin").await;
    sqlx::query("UPDATE users SET role='user' WHERE id=$1")
        .bind(admin.session.user_id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        limits::set(&pool, &admin.session, target, update).await,
        Err(limits::Error::Forbidden)
    ));
    assert_eq!(
        limits::get(&pool, target).await.unwrap(),
        Some(Limits::default())
    );
}
