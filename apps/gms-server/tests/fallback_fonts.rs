// SPDX-License-Identifier: AGPL-3.0-or-later

//! #94. Jellyfin 12.4.0 GetFallbackFontList, GetFallbackFont and FontFile
//! (https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json).
//! An unmodified server with no fonts returned [] to a signed-in viewer
//! and 401 to anonymous requests. GMS uses 404 for an unknown font name
//! where that server returned 200 with an empty body.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header, request::Builder},
    response::Response,
};
use gms_server::FallbackFonts;
use gms_store::{
    accounts,
    sessions::{self, Device},
};
use serde_json::Value;
use sqlx::PgPool;
use std::{
    fs,
    time::{Duration, UNIX_EPOCH},
};
use tower::ServiceExt;

const LIST: &str = "/FallbackFont/Fonts";
const FILE: &str = "/FallbackFont/Fonts/Light.ttf";

#[test]
fn missing_font_directory_stops_startup_before_connecting_without_echoing_paths() {
    let dir = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gms-server"))
        .env_clear()
        .env("DATABASE_URL", "postgresql://localhost:invalid/postgres")
        .env(
            "GMS_FALLBACK_FONT_DIR",
            dir.path().canonicalize().unwrap().join("private-path"),
        )
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("GMS_FALLBACK_FONT_DIR"));
    for data in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(data).contains("private-path"));
    }
}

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

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_signed_in_viewers_can_discover_the_empty_default(pool: PgPool) {
    let (app, auth) = viewer(&pool).await;
    for request in [Request::get(LIST), Request::get(FILE), Request::head(FILE)] {
        let response = send(&app, request).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let list = send(
        &app,
        Request::get(LIST).header(header::AUTHORIZATION, &auth),
    )
    .await;
    assert_eq!(list.status(), StatusCode::OK);
    assert_eq!(
        list.headers()[header::CONTENT_TYPE],
        "application/json; charset=utf-8"
    );
    assert_eq!(to_bytes(list.into_body(), 2).await.unwrap(), "[]");
    let missing = send(
        &app,
        Request::get(FILE).header(header::AUTHORIZATION, &auth),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn viewer_gets_only_the_startup_snapshot_for_exact_names(pool: PgPool) {
    let (app, auth) = viewer(&pool).await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let ttf = b"\0\x01\0\0synthetic TrueType";
    let otf = b"OTTOsynthetic OpenType";
    let light = root.join("Light.ttf");
    fs::write(&light, ttf).unwrap();
    fs::File::open(&light)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(86_400))
        .unwrap();
    fs::write(root.join("Sky Bold.otf"), otf).unwrap();
    let app = app.layer(axum::Extension(FallbackFonts::load(&root).unwrap()));
    fs::write(&light, b"changed").unwrap();
    fs::remove_file(root.join("Sky Bold.otf")).unwrap();
    fs::write(root.join("Later.ttf"), ttf).unwrap();

    let signed = |request: Builder| request.header(header::AUTHORIZATION, &auth);
    let response = send(&app, signed(Request::get(LIST))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body = to_bytes(response.into_body(), 2048).await.unwrap();
    let rows: Vec<Value> = serde_json::from_slice(&body).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["Name"], "Light.ttf");
    assert_eq!(rows[0]["Size"], ttf.len());
    assert_eq!(rows[1]["Name"], "Sky Bold.otf");
    assert_eq!(rows[1]["Size"], otf.len());
    for row in &rows {
        assert_eq!(row.as_object().unwrap().len(), 4);
        for field in ["DateCreated", "DateModified"] {
            let date = chrono::DateTime::parse_from_rfc3339(row[field].as_str().unwrap()).unwrap();
            if field == "DateModified" && row["Name"] == "Light.ttf" {
                assert_eq!(date.timestamp(), 86_400);
            }
        }
    }
    for (url, mime, bytes) in [
        (FILE, "font/ttf", &ttf[..]),
        ("/FallbackFont/Fonts/Sky%20Bold.otf", "font/otf", otf),
    ] {
        for method in ["GET", "HEAD"] {
            let request = Request::builder().method(method).uri(url);
            let response = send(&app, signed(request)).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
            assert_eq!(
                response.headers()[header::CONTENT_LENGTH],
                bytes.len().to_string()
            );
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let body = to_bytes(response.into_body(), 128).await.unwrap();
            assert_eq!(body, if method == "HEAD" { &[][..] } else { bytes });
        }
    }
    for name in [
        "..%2FLight.ttf",
        "..%5CLight.ttf",
        "%2FLight.ttf",
        "light.ttf",
        "Later.ttf",
        "Light.ttf%00",
    ] {
        let response = send(&app, signed(Request::get(format!("{LIST}/{name}")))).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{name}");
        assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
    }
    let logout = send(&app, signed(Request::post("/Sessions/Logout"))).await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    for request in [Request::get(LIST), Request::get(FILE), Request::head(FILE)] {
        let response = send(&app, signed(request)).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
