// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    browse::{self, Filter},
    catalog::{self, Item},
    progress::{self, Event, Playback},
    user_data::{Update, UserData, favorites, for_items, get, update},
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

const SECOND: i64 = 10_000_000;

async fn viewer(
    db: &mut PgConnection,
    library: Uuid,
    item_id: Uuid,
    file_id: Uuid,
    n: u8,
) -> sqlx::Result<Playback> {
    let actor =
        sqlx::query_scalar("INSERT INTO users(username, enabled) VALUES ($1,true) RETURNING id")
            .bind(format!("Viewer {n}"))
            .fetch_one(&mut *db)
            .await?;
    sqlx::query("INSERT INTO library_grants(user_id, library_id) VALUES ($1,$2)")
        .bind(actor)
        .bind(library)
        .execute(&mut *db)
        .await?;
    let session_id = sqlx::query_scalar(
        "WITH hardware AS (
             INSERT INTO devices(user_id, external_id, name) VALUES ($1,'Player','Player') RETURNING id
         )
         INSERT INTO sessions(user_id, device_id, token_digest, expires_at)
         SELECT $1,id,$2,now() + interval '1 day' FROM hardware RETURNING id"
    ).bind(actor).bind([n;32].as_slice()).fetch_one(db).await?;
    Ok(Playback {
        actor,
        session_id,
        play_session_id: Uuid::from_u128(n.into()),
        item_id,
        file_id,
    })
}

async fn viewers(pool: &PgPool, kind: &str) -> sqlx::Result<(Playback, Playback)> {
    let mut db = pool.acquire().await?;
    let library =
        sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ('Library',$1) RETURNING id")
            .bind(kind)
            .fetch_one(&mut *db)
            .await?;
    let item = if kind == "shows" {
        let series_id = catalog::create_item(&mut db, library, Item::Series, "Island").await?;
        let season_id = catalog::create_item(
            &mut db,
            library,
            Item::Season {
                series_id,
                number: 1,
            },
            "Winter",
        )
        .await?;
        Item::Episode {
            season_id,
            number: 1,
        }
    } else {
        Item::Movie
    };
    let item = catalog::create_item(&mut db, library, item, "Amber").await?;
    let edition = catalog::edition(&mut db, item, "Original").await?;
    let root = catalog::register_root(&mut db, library, "/media").await?;
    let file = Uuid::from_u128(42);
    catalog::save_file(&mut db, library, root, file, "Amber.mp4").await?;
    catalog::link_file(&mut db, edition, file).await?;
    let a = viewer(&mut db, library, item, file, 1).await?;
    let b = viewer(&mut db, library, item, file, 2).await?;
    Ok((a, b))
}

fn favorite(value: bool) -> Update {
    Update {
        is_favorite: Some(value),
        ..Default::default()
    }
}

fn watched(value: bool) -> Update {
    Update {
        played: Some(value),
        ..Default::default()
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn repeated_favorite_is_persistent_unique_and_private(pool: PgPool) -> sqlx::Result<()> {
    let (a, b) = viewers(&pool, "movies").await?;
    for _ in 0..2 {
        update(&pool, a.actor, a.item_id, favorite(true)).await?;
    }
    let options = pool.connect_options().as_ref().clone();
    pool.close().await;
    let reopened = PgPool::connect_with(options).await?;
    gms_store::initialize(&reopened).await?;
    assert_eq!(favorites(&reopened, a.actor).await?, [a.item_id]);
    assert!(favorites(&reopened, b.actor).await?.is_empty());
    assert!(
        !get(&reopened, b.actor, b.item_id)
            .await?
            .unwrap()
            .is_favorite
    );
    let removed = update(&reopened, a.actor, a.item_id, favorite(false))
        .await?
        .unwrap();
    assert!(!removed.is_favorite);
    assert!(favorites(&reopened, a.actor).await?.is_empty());
    reopened.close().await;
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn favorite_filter_applies_before_counts_and_pages(pool: PgPool) -> sqlx::Result<()> {
    let (a, b) = viewers(&pool, "shows").await?;
    update(&pool, a.actor, a.item_id, favorite(true)).await?;
    for (actor, favorite, count) in [
        (a.actor, true, 1),
        (a.actor, false, 2),
        (b.actor, true, 0),
        (b.actor, false, 3),
    ] {
        let filter = Filter {
            is_favorite: Some(favorite),
            limit: Some(1),
            ..Default::default()
        };
        let page = browse::items(&pool, actor, &filter).await?;
        assert_eq!(page.total, count);
        if favorite && actor == a.actor {
            assert_eq!(page.items[0].id, a.item_id);
        }
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn unwatch_only_changes_the_current_viewers_episode(pool: PgPool) -> sqlx::Result<()> {
    let (a, b) = viewers(&pool, "shows").await?;
    for viewer in [a, b, a, b] {
        let saved = update(&pool, viewer.actor, viewer.item_id, watched(true))
            .await?
            .unwrap();
        assert!(saved.played);
        assert_eq!(saved.play_count, 1);
    }
    update(&pool, a.actor, a.item_id, favorite(true)).await?;
    update(&pool, a.actor, a.item_id, watched(false)).await?;
    assert_eq!(
        get(&pool, a.actor, a.item_id).await?,
        Some(UserData {
            item_id: a.item_id,
            is_favorite: true,
            played: false,
            play_count: 0,
            position_ticks: 0,
        })
    );
    assert_eq!(
        for_items(&pool, b.actor, &[b.item_id]).await?,
        [UserData {
            item_id: b.item_id,
            is_favorite: false,
            played: true,
            play_count: 1,
            position_ticks: 0,
        }]
    );
    Ok(())
}

async fn set_duration(pool: &PgPool, seconds: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE media_files SET duration_ns = $1")
        .bind(seconds * 1_000_000_000_i64)
        .execute(pool)
        .await?;
    Ok(())
}

// Jellyfin 12.4.0, issue #44 T3. The 2-second Amber fixture stops at 50%.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn short_replay_counts_once_and_preserves_favorite_and_other_account(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (a, b) = viewers(&pool, "movies").await?;
    set_duration(&pool, 2).await?;
    update(
        &pool,
        a.actor,
        a.item_id,
        Update {
            is_favorite: Some(true),
            played: Some(true),
        },
    )
    .await?;
    assert!(progress::report(&pool, b, Event::Start(Some(SECOND / 2))).await?);
    for event in [
        Event::Start(Some(0)),
        Event::Progress(SECOND),
        Event::Stop(Some(SECOND)),
        Event::Stop(Some(SECOND)),
    ] {
        assert!(progress::report(&pool, a, event).await?);
    }
    let replayed = UserData {
        item_id: a.item_id,
        is_favorite: true,
        played: true,
        play_count: 2,
        position_ticks: 0,
    };
    assert_eq!(get(&pool, a.actor, a.item_id).await?, Some(replayed));
    assert!(progress::resume(&pool, a.actor).await?.is_empty());
    assert_eq!(
        get(&pool, b.actor, b.item_id)
            .await?
            .unwrap()
            .position_ticks,
        SECOND / 2
    );
    assert_eq!(
        update(&pool, a.actor, a.item_id, watched(true)).await?,
        Some(replayed)
    );
    assert!(progress::report(&pool, b, Event::Stop(Some(SECOND))).await?);
    assert_eq!(get(&pool, b.actor, b.item_id).await?.unwrap().play_count, 1);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn explicit_unwatch_suppresses_old_resume_points_but_allows_a_new_one(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (a, _) = viewers(&pool, "movies").await?;
    set_duration(&pool, 3600).await?;
    update(&pool, a.actor, a.item_id, watched(true)).await?;
    assert!(progress::report(&pool, a, Event::Start(None)).await?);
    assert!(progress::report(&pool, a, Event::Stop(Some(1800 * SECOND))).await?);
    assert_eq!(
        update(&pool, a.actor, a.item_id, favorite(true))
            .await?
            .unwrap()
            .position_ticks,
        1800 * SECOND
    );
    let reset = update(&pool, a.actor, a.item_id, watched(false))
        .await?
        .unwrap();
    assert_eq!(reset.position_ticks, 0);
    assert_eq!(reset.play_count, 0);
    assert!(reset.is_favorite);
    assert!(progress::resume(&pool, a.actor).await?.is_empty());
    let next = Playback {
        play_session_id: Uuid::from_u128(10),
        ..a
    };
    assert!(progress::report(&pool, next, Event::Start(Some(1200 * SECOND))).await?);
    assert_eq!(
        get(&pool, a.actor, a.item_id)
            .await?
            .unwrap()
            .position_ticks,
        1200 * SECOND
    );
    assert_eq!(
        progress::resume(&pool, a.actor).await?[0].position_ticks,
        1200 * SECOND
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn unavailable_items_and_revoked_grants_hide_and_protect_personal_data(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (a, _) = viewers(&pool, "movies").await?;
    update(&pool, a.actor, a.item_id, favorite(true)).await?;
    for statement in [
        "UPDATE media_files SET needs_review = true",
        "UPDATE media_files SET needs_review = false, available = false",
        "UPDATE media_files SET available = true; DELETE FROM library_grants",
    ] {
        sqlx::raw_sql(statement).execute(&pool).await?;
        assert!(get(&pool, a.actor, a.item_id).await?.is_none());
        assert!(favorites(&pool, a.actor).await?.is_empty());
        assert!(
            update(&pool, a.actor, a.item_id, watched(true))
                .await?
                .is_none()
        );
        assert!(browse::detail(&pool, a.actor, a.item_id).await?.is_none());
    }
    Ok(())
}

// Jellyfin 12.4.0 defaults: 300 s minimum duration, 5% to 90% resume range.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn long_movie_keeps_midpoint_but_excludes_intro_and_credits_from_resume(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (a, _) = viewers(&pool, "movies").await?;
    set_duration(&pool, 1000).await?;
    for (n, stopped, position, played) in
        [(1, 10, 0, false), (2, 500, 500, false), (3, 950, 0, true)]
    {
        let play = Playback {
            play_session_id: Uuid::from_u128(n),
            ..a
        };
        assert!(progress::report(&pool, play, Event::Start(None)).await?);
        assert!(progress::report(&pool, play, Event::Progress(stopped * SECOND)).await?);
        assert!(progress::report(&pool, play, Event::Stop(None)).await?);
        let saved = get(&pool, a.actor, a.item_id).await?.unwrap();
        assert_eq!(saved.played, played, "stopped at {stopped} s");
        assert_eq!(saved.position_ticks, position * SECOND);
        assert_eq!(
            progress::resume(&pool, a.actor).await?.is_empty(),
            position == 0
        );
    }
    Ok(())
}
