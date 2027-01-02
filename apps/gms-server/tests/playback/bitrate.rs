// SPDX-License-Identifier: AGPL-3.0-or-later

//! An account cap applies on a remote peer, even on a direct URL.

use super::{Library, original};
use axum::{Extension, extract::ConnectInfo, http::StatusCode};
use gms_server::access::HomeNetworks;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;

async fn set_rate(pool: &PgPool, movie: &Library, rate: i64) {
    sqlx::query("UPDATE users SET remote_bitrate=$2 WHERE id=$1")
        .bind(movie.user)
        .bind(rate)
        .execute(pool)
        .await
        .unwrap();
}

fn peer(movie: &mut Library, address: &str) {
    let nets: HomeNetworks = "192.168.10.0/24".parse().unwrap();
    let addr: SocketAddr = address.parse().unwrap();
    movie.app = movie
        .app
        .clone()
        .layer(Extension(nets))
        .layer(Extension(ConnectInfo(addr)));
}

fn refused(info: &Value) {
    assert_eq!(info["ErrorCode"], "NoCompatibleStream");
    assert_eq!(info["MediaSources"], json!([]));
    assert!(info.get("PlaySessionId").is_none());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn one_bit_below_the_file_rate_denies_remote_play_without_consuming_a_slot(pool: PgPool) {
    let mut movie = Library::new(&pool, "mp4").await;
    peer(&mut movie, "100.90.8.25:4041");
    // The Rust fixture is exactly two seconds long.
    let rate = i64::try_from(original("mp4").len()).unwrap() * 4;
    set_rate(&pool, &movie, rate - 1).await;
    refused(&movie.get_json(&movie.info()).await);
    let detail = format!("/Users/{}/Items/{}", movie.user, movie.item);
    let blocked = movie.get_json(&detail).await;
    assert_eq!(blocked["MediaSources"], json!([]));
    assert_eq!(blocked["MediaStreams"], json!([]));
    let path = movie.url(".mp4");
    let (status, _, data) = movie.read("GET", &path, Some("bytes=0-9"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(data.is_empty());
    for endpoint in ["Download", "File"] {
        let url = format!("/Items/{}/{endpoint}", movie.item);
        let (status, headers, body) = movie.read("GET", &url, Some("bytes=0-9"), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.is_empty());
        assert!(!headers.contains_key("content-disposition"));
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM playback_slots WHERE user_id=$1")
        .bind(movie.user)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    set_rate(&pool, &movie, rate).await;
    let allowed = movie.get_json(&movie.info()).await;
    assert_eq!(allowed["MediaSources"][0]["Bitrate"], rate);
    let mut expected = allowed["MediaSources"].clone();
    assert_eq!(expected[0]["Container"], "mov,mp4,m4a,3gp,3g2,mj2");
    expected[0]["Container"] = json!("mp4");
    assert_eq!(movie.get_json(&detail).await["MediaSources"], expected);
    assert_eq!(
        movie.read("GET", &path, None, None).await.2,
        original("mp4")
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn an_explicit_lan_ignores_only_the_account_rate(pool: PgPool) {
    let mut movie = Library::new(&pool, "mkv").await;
    peer(&mut movie, "192.168.10.17:4051");
    set_rate(&pool, &movie, 1).await;
    let body = movie.read("GET", &movie.url(".mkv"), None, None).await;
    assert_eq!(body.0, StatusCode::OK);
    assert_eq!(body.2, original("mkv"));
    for (query, body) in [("", 1), ("?maxStreamingBitrate=1", 20_000_000)] {
        let (status, _, reply) = movie
            .read(
                "POST",
                &format!("{}{query}", movie.info()),
                None,
                Some(json!({"MaxStreamingBitrate":body})),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        refused(&serde_json::from_slice(&reply).unwrap());
    }
    let path = format!("{}&MaxStreamingBitrate=1", movie.url(".mkv"));
    let blocked = movie.read("GET", &path, None, None).await;
    assert_eq!(blocked.0, StatusCode::FORBIDDEN);
    assert!(blocked.2.is_empty());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn unknown_duration_is_only_eligible_without_a_rate_limit(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    sqlx::query("UPDATE media_files SET duration_ns=NULL WHERE id=$1")
        .bind(movie.source)
        .execute(&pool)
        .await
        .unwrap();
    let original = movie.get_json(&movie.info()).await;
    assert_eq!(original["MediaSources"][0]["SupportsDirectPlay"], true);
    set_rate(&pool, &movie, 20_000_000).await;
    refused(&movie.get_json(&movie.info()).await);
    let blocked = movie.read("GET", &movie.url(".mp4"), None, None).await;
    assert_eq!(blocked.0, StatusCode::FORBIDDEN);
    assert!(blocked.2.is_empty());
}
