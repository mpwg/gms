// SPDX-License-Identifier: AGPL-3.0-or-later

//! #6. Plezy 2.26.0 Linux arm64 uses ApiKey and DeviceId on a range
//! request with no authorization headers. See contracts/clients.md.

use super::{
    Body, Library, PgPool, Request, ServiceExt, StatusCode, accounts, header, original, sessions,
    to_bytes,
};

async fn read(c: &Library, path: &str, method: &str, expected: StatusCode) -> Vec<u8> {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::RANGE, "bytes=12-120")
        .body(Body::empty())
        .unwrap();
    let response = c.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), expected);
    if expected.is_success() {
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
    }
    let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
    if method == "HEAD" || expected.is_client_error() {
        assert!(bytes.is_empty());
    }
    bytes.to_vec()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_ranges_require_a_live_session_device_and_library(pool: PgPool) {
    let c = Library::new(&pool, "mkv").await;
    let url = format!(
        "/Videos/{}/stream?Static=true&ApiKey={}&DeviceId=tablet&Container=mkv&MediaSourceId={}",
        c.item.simple(),
        c.login.token,
        c.source.simple()
    );
    let bytes = read(&c, &url, "GET", StatusCode::PARTIAL_CONTENT).await;
    assert_eq!(bytes, &original("mkv")[12..=120]);
    read(&c, &url, "HEAD", StatusCode::OK).await;
    read(
        &c,
        &url.replace("&DeviceId=tablet", ""),
        "GET",
        StatusCode::UNAUTHORIZED,
    )
    .await;
    read(
        &c,
        &url.replace("tablet", "phone"),
        "GET",
        StatusCode::FORBIDDEN,
    )
    .await;
    accounts::set_grant(&pool, c.admin, c.user, c.library, false)
        .await
        .unwrap();
    read(&c, &url, "GET", StatusCode::NOT_FOUND).await;
    accounts::set_grant(&pool, c.admin, c.user, c.library, true)
        .await
        .unwrap();
    sessions::logout(&pool, &c.login.token, None).await.unwrap();
    read(&c, &url, "GET", StatusCode::UNAUTHORIZED).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_round_trips_the_mp4_container_list_only_for_mp4(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    let source = &c.get_json(&c.info()).await["MediaSources"][0];
    let formats = source["Container"].as_str().unwrap();
    assert_eq!(formats, "mov,mp4,m4a,3gp,3g2,mj2");
    let url = format!(
        "{}&ApiKey={}&DeviceId=tablet&Container={}",
        c.url(""),
        c.login.token,
        formats.replace(',', "%2C")
    );
    let bytes = read(&c, &url, "GET", StatusCode::PARTIAL_CONTENT).await;
    assert_eq!(bytes, &original("mp4")[12..=120]);
    read(&c, &format!("{url},mkv"), "GET", StatusCode::NOT_FOUND).await;
    read(
        &c,
        &url.replace("/stream?", "/stream.mkv?"),
        "GET",
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_url_credentials_only_grant_video_bytes_and_reject_ambiguity(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    let token = &c.login.token;
    let other = Library::login(&pool, "Robin", "phone").await;
    for method in ["GET", "POST"] {
        read(
            &c,
            &format!("{}?ApiKey={token}", c.info()),
            method,
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
    let path = c.url(".mp4");
    for query in [
        format!("ApiKey={}", other.token),
        format!("apikey={token}"),
        format!("api_key={token}"),
        format!("ApiKey={token}&ApiKey={token}"),
        format!("ApiKey={token}&api_key={}", other.token),
        format!("ApiKey={token}&%41piKey={token}"),
        "ApiKey=".to_owned(),
    ] {
        let (status, _, bytes) = c.read("GET", &format!("{path}&{query}"), None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(bytes.is_empty());
    }
    let url = format!("{path}&ApiKey={token}");
    let (status, _, data) = c.read("GET", &url, Some("bytes=12-120"), None).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(data, &original("mp4")[12..=120]);
}

// Plezy 2.26.0 Linux reports the item and file without PlaySessionId,
// even after receiving a valid ID in PlaybackInfo. Only an authenticated
// GET for the exact same source may supply that missing association.
fn notification(c: &Library, ticks: i64) -> serde_json::Value {
    serde_json::json!({
        "ItemId": c.item.simple().to_string(),
        "MediaSourceId": c.source.simple().to_string(),
        "PositionTicks": ticks,
        "AudioStreamIndex":1, "SubtitleStreamIndex":-1,
    })
}

async fn notify(c: &Library, suffix: &str, body: serde_json::Value, expected: StatusCode) {
    let path = format!("/Sessions/Playing{suffix}");
    let (status, _, bytes) = c.read("POST", &path, None, Some(body)).await;
    assert_eq!(status, expected, "POST {path}");
    assert!(bytes.is_empty());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_direct_without_play_id_keeps_the_exact_stop_across_devices(pool: PgPool) {
    use super::{MIDPOINT, first_resume, interval, interval_info, restart_on_television};
    let (c, _) = interval(&pool).await;
    let info = interval_info(&c).await;
    assert!(info["PlaySessionId"].is_string());
    let url = format!("{}&ApiKey={}&DeviceId=tablet", c.url(""), c.login.token);
    read(&c, &url, "GET", StatusCode::PARTIAL_CONTENT).await;
    let mut start = notification(&c, 2_400_000_000);
    start["PlayMethod"] = "DirectPlay".into();
    notify(&c, "", start, StatusCode::NO_CONTENT).await;
    read(&c, &url, "GET", StatusCode::PARTIAL_CONTENT).await;
    notify(
        &c,
        "/Progress",
        notification(&c, MIDPOINT - 1),
        StatusCode::NO_CONTENT,
    )
    .await;
    let mut stop = notification(&c, MIDPOINT);
    stop["Failed"] = false.into();
    notify(&c, "/Stopped", stop, StatusCode::NO_CONTENT).await;
    let (c, _) = restart_on_television(&pool, c).await;
    assert_eq!(first_resume(&c).await, Ok(MIDPOINT));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_reports_cannot_claim_a_reservation_or_ignore_explicit_ids(pool: PgPool) {
    let c = Library::new(&pool, "mkv").await;
    let info = c.get_json(&c.info()).await;
    let url = format!("{}&ApiKey={}&DeviceId=tablet", c.url(""), c.login.token);
    read(&c, &url, "HEAD", StatusCode::OK).await;
    let body = notification(&c, 100);
    notify(&c, "", body.clone(), StatusCode::FORBIDDEN).await;
    read(&c, &url, "GET", StatusCode::PARTIAL_CONTENT).await;
    for field in ["DeviceId", "UserId", "SessionId", "MediaSourceId"] {
        let mut wrong = body.clone();
        wrong[field] = c.admin.to_string().into();
        notify(&c, "", wrong, StatusCode::FORBIDDEN).await;
    }
    notify(&c, "?deviceId=phone", body.clone(), StatusCode::FORBIDDEN).await;
    let mut explicit = body.clone();
    explicit["PlaySessionId"] = info["PlaySessionId"].clone();
    let conflict = format!("?playSessionId={}", c.admin);
    notify(&c, &conflict, explicit.clone(), StatusCode::BAD_REQUEST).await;
    notify(&c, "", explicit.clone(), StatusCode::NO_CONTENT).await;
    notify(&c, "/Stopped", body, StatusCode::FORBIDDEN).await;
    notify(&c, "/Stopped", explicit, StatusCode::NO_CONTENT).await;
}
