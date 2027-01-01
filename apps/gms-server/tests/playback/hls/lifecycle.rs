// SPDX-License-Identifier: AGPL-3.0-or-later

//! #64. A pending Jellyfin 12.4.0 playback can be replaced or stopped
//! before the first playlist GET starts the worker.

use super::{Library, Presentation, get, setup, slots};
use axum::http::StatusCode;
use gms_server::worker::{Error, Worker};
use serde_json::json;
use sqlx::PgPool;
use std::time::Duration;
use tokio::time::timeout;
use uuid::Uuid;

async fn pending(movie: &Library) -> Presentation {
    let info = Presentation::request(movie, None).await;
    let playlist = info["MediaSources"][0]["TranscodingUrl"]
        .as_str()
        .unwrap()
        .to_owned();
    Presentation {
        info,
        playlist,
        init: String::new(),
        segments: Vec::new(),
    }
}

fn job(playlist: &str) -> Uuid {
    playlist.rsplit('/').nth(1).unwrap().parse().unwrap()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn seek_during_admission_prevents_a_late_worker_start_and_slot_claim(pool: PgPool) {
    let (movie, server, _) = setup(&pool).await;
    let client = Worker::new(server.socket());
    let old = pending(&movie).await;
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('gms.playback'), hashtext($1::uuid::text))")
        .bind(movie.user)
        .execute(&mut *lock)
        .await
        .unwrap();
    let mut stale = std::pin::pin!(movie.read("GET", &old.playlist, None, None));
    // Replace the generation only once the old request has passed its
    // initial URL lookup and PostgreSQL confirms it is waiting for us.
    let blocked = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM pg_locks WHERE locktype='advisory'
                AND NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",
        )
        .fetch_one(&mut *lock)
        .await
        .unwrap()
        {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        _ = &mut stale => panic!("playlist did not wait for admission"),
        result = timeout(Duration::from_secs(5), blocked) => result.expect("no blocked GET"),
    }
    let next = timeout(
        Duration::from_secs(5),
        Presentation::request(&movie, Some(&old)),
    )
    .await
    .expect("seek waited for the pending GET");
    let url = next["MediaSources"][0]["TranscodingUrl"].as_str().unwrap();
    assert_eq!(next["PlaySessionId"], old.info["PlaySessionId"]);
    assert_ne!(url, old.playlist);
    lock.commit().await.unwrap();
    let (status, _, bytes) = stale.await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(bytes.is_empty());
    assert_eq!(
        (client.status(job(&old.playlist)).await, slots(&pool).await),
        (Err(Error::NotFound), 0)
    );
    get(&movie, url).await;
    assert!(client.status(job(url)).await.is_ok());
    assert_eq!(slots(&pool).await, 1);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_the_owner_can_stop_an_unstarted_presentation_and_prevent_late_gets(pool: PgPool) {
    let (mut movie, server, _) = setup(&pool).await;
    let play = pending(&movie).await;
    let stop = "/Sessions/Playing/Stopped";
    let body = json!({
        "PlaySessionId": play.info["PlaySessionId"],
        "ItemId": movie.item, "MediaSourceId": movie.source, "PositionTicks": 0
    });
    for (user, device) in [("Lee", "television"), ("Robin", "desktop")] {
        let login = Library::login(&pool, user, device).await;
        let owner = std::mem::replace(&mut movie.login, login);
        let (status, _, bytes) = movie.read("POST", stop, None, Some(body.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(bytes.is_empty());
        movie.login = owner;
    }
    let mut mismatch = body.clone();
    mismatch["MediaSourceId"] = json!(Uuid::nil());
    assert_eq!(
        movie.read("POST", stop, None, Some(mismatch)).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, _, bytes) = movie.read("POST", stop, None, Some(body)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(bytes.is_empty());
    let (status, _, bytes) = movie.read("GET", &play.playlist, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(bytes.is_empty());
    assert_eq!(slots(&pool).await, 0);
    assert_eq!(
        Worker::new(server.socket())
            .status(job(&play.playlist))
            .await,
        Err(Error::NotFound)
    );
}
