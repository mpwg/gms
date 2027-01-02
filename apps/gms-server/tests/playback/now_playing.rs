// SPDX-License-Identifier: AGPL-3.0-or-later

//! #91 T3. Jellyfin 12.4.0 kept the reported movie, source and position
//! when a second account attempted to stop it. Only the player advanced it.

use super::{Body, Library, Request, ServiceExt, StatusCode, Value, accounts, header, json};
use sqlx::PgPool;

const TABLET: &str = "/Sessions?deviceId=tablet";

async fn submit(client: &Library, info: &Value, path: &str, position: i64, paused: bool) {
    let report = json!({
        "ItemId":client.item.as_simple(),
        "MediaSourceId":info["MediaSources"][0]["Id"],
        "PlaySessionId":info["PlaySessionId"],
        "PositionTicks":position, "CanSeek":true, "IsMuted":paused,
        "IsPaused":paused,"PlayMethod":"DirectPlay"
    });
    let (status, _, _) = client.read("POST", path, None, Some(report)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t3_denied_stop_leaves_the_reported_source_and_position_intact(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let info = movie.get_json(&movie.info()).await;
    assert!(
        movie.get_json(TABLET).await[0]
            .get("NowPlayingItem")
            .is_none()
    );
    submit(&movie, &info, "/Sessions/Playing", 0, false).await;
    submit(
        &movie,
        &info,
        "/Sessions/Playing/Progress",
        9_000_000,
        false,
    )
    .await;
    let before = movie.get_json(TABLET).await;
    let playing = &before[0]["NowPlayingItem"];
    assert_eq!(playing["Id"], movie.item.simple().to_string());
    assert_eq!(playing["Name"], "Amber");
    assert_eq!(playing["Type"], "Movie");
    assert_eq!(playing["MediaType"], "Video");
    assert_eq!(playing["ServerId"], before[0]["ServerId"]);
    assert!(playing.get("Path").is_none());
    assert_eq!(
        before[0]["PlayState"],
        json!({
            "PositionTicks":9000000,"MediaSourceId":info["MediaSources"][0]["Id"],
            "PlayMethod":"DirectPlay","IsPaused":false,"IsMuted":false,
            "CanSeek":true,"RepeatMode":"RepeatNone","PlaybackOrder":"Default"
        })
    );

    accounts::create_user(&pool, movie.admin, "Sam", "fixture".into())
        .await
        .unwrap();
    let stranger = Library::login(&pool, "Sam", "phone").await;
    let target = movie.login.session.id.as_simple();
    let req = Request::post(format!("/Sessions/{target}/Playing/Stop"))
        .header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{}""#, stranger.token),
        )
        .body(Body::empty())
        .unwrap();
    let denied = movie.app.clone().oneshot(req).await.unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(movie.get_json(TABLET).await, before);
    submit(
        &movie,
        &info,
        "/Sessions/Playing/Progress",
        12_000_000,
        true,
    )
    .await;
    let advanced = movie.get_json(TABLET).await;
    assert_eq!(advanced[0]["PlayState"]["PositionTicks"], 12_000_000);
    assert_eq!(advanced[0]["PlayState"]["IsPaused"], true);
    assert_eq!(advanced[0]["PlayState"]["IsMuted"], true);
    submit(
        &movie,
        &info,
        "/Sessions/Playing/Stopped",
        12_000_000,
        false,
    )
    .await;
    let stopped = movie.get_json(TABLET).await;
    assert!(stopped[0].get("NowPlayingItem").is_none());
    assert!(stopped[0]["PlayState"].get("MediaSourceId").is_none());
    assert!(stopped[0]["PlayState"].get("PositionTicks").is_none());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_player_status_does_not_change_position_or_heartbeat(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let info = movie.get_json(&movie.info()).await;
    submit(&movie, &info, "/Sessions/Playing", 0, true).await;
    let before = movie.get_json(TABLET).await;
    let invalid = json!({"ItemId":movie.item.as_simple(),"MediaSourceId":movie.source.as_simple(),
        "PlaySessionId":info["PlaySessionId"],"PositionTicks":9000000,
        "IsPaused":false,"PlayMethod":"Never"});
    let (status, _, _) = movie
        .read("POST", "/Sessions/Playing/Progress", None, Some(invalid))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(movie.get_json(TABLET).await, before);
}
