// SPDX-License-Identifier: AGPL-3.0-or-later

//! #92. GetBitrateTestBytes in Jellyfin OpenAPI 12.4.0
//! (https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json).
//! Lengths, header handling and validation follow requests to an unmodified
//! Jellyfin 12.4.0 server on Linux arm64 with a regular user session.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header, request::Builder},
    response::Response,
};
use gms_store::{
    accounts,
    sessions::{self, Device},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

async fn send(app: &Router, request: Builder) -> Response {
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn viewer(pool: &PgPool) -> (Router, String) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    accounts::create_user(pool, admin, "Alex", "fixture".into())
        .await
        .unwrap();
    let login = sessions::authenticate(
        pool,
        "Alex",
        "fixture".into(),
        Device {
            id: "tablet",
            name: "Screen",
        },
    )
    .await
    .unwrap();
    (app, format!(r#"MediaBrowser Token="{}""#, login.token))
}

fn probe(auth: &str, query: &str) -> Builder {
    Request::get(format!("/Playback/BitrateTest{query}")).header(header::AUTHORIZATION, auth)
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn authentication_precedes_size_validation(pool: PgPool) {
    let app = gms_server::router(pool).await.unwrap();
    for request in [
        Request::get("/Playback/BitrateTest?size=wrong"),
        probe(r#"MediaBrowser Token="invalid""#, "?size=0"),
    ] {
        let response = send(&app, request).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn the_first_size_selects_the_rounded_binary_body_without_a_playback_slot(pool: PgPool) {
    let (app, auth) = viewer(&pool).await;
    for (query, expected) in [
        ("", 131_072),
        ("?size=1", 16),
        ("?size=16", 16),
        ("?size=17", 32),
        ("?Size=32", 32),
        ("?size=48&size=82", 64),
        ("?size=200", 256),
        ("?size=512", 512),
        ("?size=4097", 8192),
        ("?size=102400", 131_072),
    ] {
        let response = send(&app, probe(&auth, query)).await;
        assert_eq!(response.status(), StatusCode::OK, "{query}");
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/octet-stream"
        );
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH],
            expected.to_string(),
            "{query}"
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), expected).await.unwrap();
        assert_eq!(bytes.len(), expected, "{query}");
    }
    let slots: i64 = sqlx::query_scalar("SELECT count(*) FROM playback_slots")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(slots, 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn repeated_requests_return_fresh_bytes_and_ignore_ranges(pool: PgPool) {
    let (app, auth) = viewer(&pool).await;
    let read = async || {
        let request = probe(&auth, "?size=80").header(header::RANGE, "bytes=0-9");
        let response = send(&app, request).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(header::CONTENT_RANGE));
        let bytes = to_bytes(response.into_body(), 128).await.unwrap();
        assert_eq!(bytes.len(), 128);
        bytes
    };
    assert_ne!(read().await, read().await);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn an_interrupted_maximum_probe_only_needs_a_bounded_first_frame(pool: PgPool) {
    let (app, auth) = viewer(&pool).await;
    let response = send(&app, probe(&auth, "?size=100000000")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "134217728");
    let frame = response.into_body().frame().await.unwrap().unwrap();
    assert!((1..=64 * 1024).contains(&frame.into_data().unwrap().len()));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn size_errors_distinguish_empty_malformed_and_out_of_range_values(pool: PgPool) {
    let (app, auth) = viewer(&pool).await;
    let range =
        "The requested size must be greater than or equal to 1 and less than or equal to 100000000";
    for (query, message) in [
        ("?size=", "The value '' is invalid."),
        ("?size=%20", "The value ' ' is invalid."),
        ("?Size=wrong", "The value 'wrong' is not valid."),
        ("?size=2147483648", "The value '2147483648' is not valid."),
        ("?size=-1", range),
        ("?size=0", range),
        ("?size=100000001", range),
    ] {
        let response = send(&app, probe(&auth, query)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(problem["errors"], json!({ "size": [message] }), "{query}");
    }
}
