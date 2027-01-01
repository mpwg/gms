// SPDX-License-Identifier: AGPL-3.0-or-later

//! Direct Play can start before the first Sessions/Playing report.

use super::{Library, original, report};
use axum::http::StatusCode;
use sqlx::PgPool;
use uuid::Uuid;

async fn limited(pool: &PgPool) -> Library {
    let movie = Library::new(pool, "mp4").await;
    sqlx::query("UPDATE users SET max_streams=1 WHERE id=$1")
        .bind(movie.user)
        .execute(pool)
        .await
        .unwrap();
    movie
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn direct_ranges_share_the_last_slot_with_reports(pool: PgPool) {
    let mut movie = limited(&pool).await;
    let url = movie.url(".mp4");
    let probe = movie.get_json(&movie.info()).await;
    let tv = Library::login(&pool, "Lee", "television").await;
    assert_eq!(movie.read("HEAD", &url, None, None).await.0, StatusCode::OK);
    let miss = movie.read("GET", &url, Some("bytes=99999999-"), None).await;
    assert_eq!(miss.0, StatusCode::RANGE_NOT_SATISFIABLE);
    let original = original("mp4");
    let first = movie.read("GET", &url, Some("bytes=0-8"), None).await;
    assert_eq!(first.0, StatusCode::PARTIAL_CONTENT);
    assert_eq!(first.2, &original[..9]);
    let tablet = std::mem::replace(&mut movie.login, tv);
    let blocked = movie.read("GET", &url, Some("bytes=2-5"), None).await;
    assert_eq!(blocked.0, StatusCode::TOO_MANY_REQUESTS);
    assert!(blocked.2.is_empty());
    let tv = std::mem::replace(&mut movie.login, tablet);
    report(&movie, movie.item, &probe, "/Sessions/Playing", 0).await;
    let same = format!(
        "{url}&PlaySessionId={}",
        probe["PlaySessionId"].as_str().unwrap()
    );
    for path in [&url, &same, &same] {
        let seek = movie.read("GET", path, Some("bytes=90-99"), None).await;
        assert_eq!(seek.0, StatusCode::PARTIAL_CONTENT);
        assert_eq!(seek.2, &original[90..100]);
    }
    report(&movie, movie.item, &probe, "/Sessions/Playing/Stopped", 1).await;
    let stale = movie.read("GET", &same, None, None).await;
    assert!(!stale.0.is_success());
    assert!(stale.2.is_empty());
    movie.login = tv;
    let available = movie.read("GET", &url, None, None).await;
    assert_eq!(available.0, StatusCode::OK);
    assert_eq!(available.2, original);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn another_device_can_start_after_probes_and_invalid_requests(pool: PgPool) {
    let mut movie = limited(&pool).await;
    let url = movie.url(".mp4");
    let _ = movie.get_json(&movie.info()).await;
    let head = movie.read("HEAD", &url, None, None).await;
    assert_eq!(head.0, StatusCode::OK);
    assert_eq!(
        movie
            .read("GET", &url, Some("bytes=99999999-"), None)
            .await
            .0,
        StatusCode::RANGE_NOT_SATISFIABLE
    );
    let bad = format!("{url}&PlaySessionId={}", Uuid::nil());
    let rejected = movie.read("GET", &bad, None, None).await;
    assert!(!rejected.0.is_success());
    assert!(rejected.2.is_empty());
    movie.login = Library::login(&pool, "Lee", "television").await;
    let started = movie.read("GET", &url, None, None).await;
    assert_eq!(started.0, StatusCode::OK);
    assert_eq!(started.2, original("mp4"));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_short_read_after_validation_fails_the_response_and_releases_capacity(pool: PgPool) {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, header},
    };
    use tower::ServiceExt;
    let movie = limited(&pool).await;
    let url = movie.url(".mp4");
    let request = Request::builder()
        .uri(&url)
        .header(
            header::AUTHORIZATION,
            format!(
                r#"MediaBrowser DeviceId="{}", Token="{}""#,
                movie.login.session.external_id, movie.login.token
            ),
        )
        .body(Body::empty())
        .unwrap();
    let response = movie.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let path = movie.dir.path().join("amber.mp4");
    std::fs::write(path, []).unwrap();
    assert!(
        to_bytes(response.into_body(), 2 * 1024 * 1024)
            .await
            .is_err()
    );
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM playback_slots WHERE user_id=$1 AND expires_at>clock_timestamp()",
    )
    .bind(movie.user)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(active, 0);
}
