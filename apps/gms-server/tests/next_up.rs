// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local GetNextUp checks for #41, based on the Jellyfin OpenAPI 12.4.0
//! query and BaseItemDtoQueryResult at
//! https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use gms_store::{
    accounts,
    catalog::{self, Item},
    sessions::{self, Device, Login},
    user_data::{self, Update},
};
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

async fn query(app: &Router, viewer: Option<&Login>, params: &str, expected: StatusCode) -> Value {
    let mut request = Request::get(format!("/Shows/NextUp?{params}"));
    if let Some(viewer) = viewer {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{}""#, viewer.token),
        );
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "GET /Shows/NextUp?{params}");
    if expected == StatusCode::OK {
        assert_eq!(
            response.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .split(';')
                .next(),
            Some("application/json")
        );
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    } else {
        Value::Null
    }
}

async fn login(pool: &PgPool, name: &str) -> Login {
    sessions::authenticate(
        pool,
        name,
        "fixture".into(),
        Device {
            id: "tablet",
            name: "Screen",
        },
    )
    .await
    .unwrap()
}

struct Fixture {
    app: Router,
    admin: Uuid,
    viewer: Login,
    library: Uuid,
}

impl Fixture {
    async fn new(pool: &PgPool) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let user = accounts::create_user(pool, admin, "Alex", "fixture".into())
            .await
            .unwrap();
        let viewer = login(pool, "Alex").await;
        let library = library(pool).await;
        accounts::set_grant(pool, admin, user, library, true)
            .await
            .unwrap();
        Self {
            app,
            admin,
            viewer,
            library,
        }
    }

    async fn read(&self, params: &str) -> Value {
        query(&self.app, Some(&self.viewer), params, StatusCode::OK).await
    }
}

async fn library(pool: &PgPool) -> Uuid {
    sqlx::query_scalar("INSERT INTO libraries(kind,name) VALUES ('shows','TV') RETURNING id")
        .fetch_one(pool)
        .await
        .unwrap()
}

struct Show {
    id: Uuid,
    first: Uuid,
    second: Uuid,
    next_season: Uuid,
}

async fn show(pool: &PgPool, library: Uuid, name: &str) -> Show {
    let mut db = pool.acquire().await.unwrap();
    let root = catalog::register_root(&mut db, library, &format!("/fixture/{library}"))
        .await
        .unwrap();
    let series_id = catalog::create_item(&mut db, library, Item::Series, name)
        .await
        .unwrap();
    let mut episodes = Vec::new();
    // Insert the later season first. Names and insertion order disagree with episode order.
    for (season, number, title) in [(2, 1, "Arrival"), (1, 10, "Bay"), (1, 2, "Crossing")] {
        let season_id = catalog::create_item(
            &mut db,
            library,
            Item::Season {
                series_id,
                number: season,
            },
            &format!("Season {season}"),
        )
        .await
        .unwrap();
        let episode =
            catalog::create_item(&mut db, library, Item::Episode { season_id, number }, title)
                .await
                .unwrap();
        let edition = catalog::edition(&mut db, episode, "Original")
            .await
            .unwrap();
        let file = Uuid::new_v4();
        catalog::save_file(&mut db, library, root, file, &format!("{episode}.mkv"))
            .await
            .unwrap();
        catalog::link_file(&mut db, edition, file).await.unwrap();
        episodes.push(episode);
    }
    Show {
        id: series_id,
        first: episodes[2],
        second: episodes[1],
        next_season: episodes[0],
    }
}

async fn watch(pool: &PgPool, actor: Uuid, item: Uuid) {
    let data = user_data::update(
        pool,
        actor,
        item,
        Update {
            played: Some(true),
            ..Update::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert!(data.played);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn one_next_episode_per_started_show_advances_across_seasons_per_account(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let harbor = show(&pool, f.library, "Harbor").await;
    show(&pool, f.library, "Unstarted").await;
    let actor = f.viewer.session.user_id;
    watch(&pool, actor, harbor.first).await;
    let page = f.read("").await;
    assert_eq!(page["TotalRecordCount"], 1);
    assert_eq!(page["Items"].as_array().unwrap().len(), 1);
    let next = &page["Items"][0];
    assert_eq!(next["Id"], harbor.second.simple().to_string());
    assert_eq!(next["SeriesId"], harbor.id.simple().to_string());
    assert_eq!(next["ParentIndexNumber"], 1);
    assert_eq!(next["IndexNumber"], 10);
    assert_eq!(next["Type"], "Episode");
    assert_eq!(next["UserData"]["Played"], false);

    let other = login(&pool, "Robin").await;
    let theirs = query(&f.app, Some(&other), "", StatusCode::OK).await;
    assert_eq!(theirs["TotalRecordCount"], 0);
    watch(&pool, actor, harbor.second).await;
    let latest = f.read("").await;
    assert_eq!(
        latest["Items"][0]["Id"],
        harbor.next_season.simple().to_string()
    );
    assert_eq!(latest["Items"][0]["ParentIndexNumber"], 2);
    assert_eq!(latest["Items"][0]["IndexNumber"], 1);
    watch(&pool, actor, harbor.next_season).await;
    assert_eq!(f.read("").await["TotalRecordCount"], 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn unavailable_and_unreviewed_files_are_skipped_until_restored(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let harbor = show(&pool, f.library, "Harbor").await;
    watch(&pool, f.viewer.session.user_id, harbor.first).await;
    let choices = catalog::choices(&mut pool.acquire().await.unwrap(), f.library, harbor.second)
        .await
        .unwrap();
    for (available, needs_review, expected) in [
        (false, false, harbor.next_season),
        (true, true, harbor.next_season),
        (true, false, harbor.second),
    ] {
        sqlx::query("UPDATE media_files SET available=$2, needs_review=$3 WHERE id=$1")
            .bind(choices[0].file_id)
            .bind(available)
            .bind(needs_review)
            .execute(&pool)
            .await
            .unwrap();
        let page = f.read("").await;
        assert_eq!(page["TotalRecordCount"], 1);
        assert_eq!(page["Items"][0]["Id"], expected.simple().to_string());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn filters_and_paging_operate_on_one_candidate_per_visible_series(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let actor = f.viewer.session.user_id;
    let second = library(&pool).await;
    accounts::set_grant(&pool, f.admin, actor, second, true)
        .await
        .unwrap();
    let zeta = show(&pool, second, "Zeta").await;
    let alpha = show(&pool, f.library, "Alpha").await;
    for series in [&zeta, &alpha] {
        watch(&pool, actor, series.first).await;
    }

    let page = f.read("StartIndex=1&limit=1&EnableUserData=false").await;
    assert_eq!(page["StartIndex"], 1);
    assert_eq!(page["TotalRecordCount"], 2);
    assert_eq!(page["Items"].as_array().unwrap().len(), 1);
    assert_eq!(page["Items"][0]["Id"], zeta.second.simple().to_string());
    assert!(page["Items"][0].get("UserData").is_none());
    let beyond = f.read("startIndex=2&Limit=1").await;
    assert_eq!(beyond["TotalRecordCount"], 2);
    assert!(beyond["Items"].as_array().unwrap().is_empty());
    for filter in [
        format!("SeriesId={}", zeta.id.simple()),
        format!("parentId={second}"),
        format!("ParentId={}", zeta.id),
    ] {
        let page = f.read(&filter).await;
        assert_eq!(page["TotalRecordCount"], 1);
        assert_eq!(page["Items"][0]["Id"], zeta.second.simple().to_string());
    }
    let unrelated = f
        .read(&format!("seriesId={}&parentId={second}", alpha.id))
        .await;
    assert_eq!(unrelated["TotalRecordCount"], 0);

    accounts::set_grant(&pool, f.admin, actor, second, false)
        .await
        .unwrap();
    let remaining = f.read("").await;
    assert_eq!(remaining["TotalRecordCount"], 1);
    assert_eq!(
        remaining["Items"][0]["Id"],
        alpha.second.simple().to_string()
    );
    let hidden = f.read(&format!("seriesId={}", zeta.id)).await;
    assert_eq!(hidden["TotalRecordCount"], 0);
    assert!(hidden["Items"].as_array().unwrap().is_empty());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn next_up_authenticates_the_request_and_rejects_bad_filters(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    query(&f.app, None, "", StatusCode::UNAUTHORIZED).await;
    let viewer = Some(&f.viewer);
    query(
        &f.app,
        viewer,
        &format!("UserId={}", f.admin),
        StatusCode::FORBIDDEN,
    )
    .await;
    for params in [
        "seriesId=bad",
        "ParentId=bad",
        "userId=bad",
        "StartIndex=-1",
        "limit=2147483648",
        "enableResumable=bad",
        "EnableRewatching=invalid",
        "EnableTotalRecordCount=invalid",
        "enableUserData=bad",
        "EnableImages=bad",
        "ImageTypeLimit=-1",
    ] {
        query(&f.app, viewer, params, StatusCode::BAD_REQUEST).await;
    }
}

// Jellyfin 12.4.0 returns the first unseen episode of an explicitly requested
// series, even before its first playback. The unfiltered view stays empty.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn explicit_series_allows_first_play_and_count_can_be_disabled(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let harbor = show(&pool, f.library, "Harbor").await;
    for params in ["", "enableResumable=true", "enableRewatching=true"] {
        let page = f.read(params).await;
        assert!(page["Items"].as_array().unwrap().is_empty());
        assert_eq!(page["TotalRecordCount"], 0);
    }
    let params = format!("userId={}&seriesId={}", f.viewer.session.user_id, harbor.id);
    let first = f.read(&params).await;
    assert_eq!(first["TotalRecordCount"], 1);
    assert_eq!(first["StartIndex"], 0);
    assert_eq!(first["Items"][0]["Id"], harbor.first.simple().to_string());
    assert_eq!(first["Items"][0]["UserData"]["Played"], false);
    let uncounted = f
        .read(&format!("{params}&enableTotalRecordCount=false"))
        .await;
    assert_eq!(uncounted["TotalRecordCount"], 0);
    assert_eq!(uncounted["Items"], first["Items"]);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn resume_and_rewatch_flags_select_a_viewers_in_progress_episode(pool: PgPool) {
    use gms_store::progress::{self, Event, Playback};

    let f = Fixture::new(&pool).await;
    let harbor = show(&pool, f.library, "Harbor").await;
    let actor = f.viewer.session.user_id;
    let session_id = f.viewer.session.id;
    let choices = catalog::choices(&mut pool.acquire().await.unwrap(), f.library, harbor.first)
        .await
        .unwrap();
    let play = Playback {
        actor,
        session_id,
        play_session_id: progress::reserve(&pool, actor, session_id, harbor.first)
            .await
            .unwrap(),
        item_id: harbor.first,
        file_id: choices[0].file_id,
    };
    assert!(
        progress::report(&pool, play, Event::Start(Some(600_000_000)))
            .await
            .unwrap()
    );
    let page = f.read("").await;
    assert_eq!(page["Items"][0]["Id"], harbor.first.simple().to_string());
    assert_eq!(
        page["Items"][0]["UserData"]["PlaybackPositionTicks"],
        600_000_000
    );
    assert_eq!(f.read("EnableResumable=false").await["TotalRecordCount"], 0);

    watch(&pool, actor, harbor.first).await;
    assert!(
        progress::report(&pool, play, Event::Progress(700_000_000))
            .await
            .unwrap()
    );
    assert_eq!(
        f.read("").await["Items"][0]["Id"],
        harbor.second.simple().to_string()
    );
    let rewatch = f.read("EnableRewatching=true").await;
    assert_eq!(rewatch["Items"][0]["Id"], harbor.first.simple().to_string());
    assert_eq!(rewatch["Items"][0]["UserData"]["Played"], true);
}
