// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    browse::{self, Filter},
    catalog::{self, Item},
    progress::{self, Event, Playback},
    user_data::{Update, UserData, favorites, for_items, get, rate, update},
};
use sqlx::{PgConnection, PgPool};
use std::time::Duration;
use tokio::time::timeout;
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
                number: 2,
            },
            "Winter",
        )
        .await?;
        Item::Episode {
            season_id,
            number: 3,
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

// #91. Jellyfin 12.4.0 UserData.Key on synthetic shows uses the series UUID
// followed by the season and episode numbers, each at least three digits.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn show_keys_follow_the_series_and_numbers_before_and_after_a_write(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (a, _) = viewers(&pool, "shows").await?;
    let (season, series): (Uuid, Uuid) =
        sqlx::query_as("SELECT id, parent_id FROM items WHERE kind='season'")
            .fetch_one(&pool)
            .await?;
    for (item, expected) in [
        (series, series.to_string()),
        (season, format!("{series}002")),
        (a.item_id, format!("{series}002003")),
    ] {
        let fresh = get(&pool, a.actor, item).await?.unwrap();
        assert_eq!(fresh.key, expected);
        let saved = update(&pool, a.actor, item, favorite(true)).await?.unwrap();
        assert_eq!(saved.key, expected);
        assert_eq!(get(&pool, a.actor, item).await?, Some(saved));
    }

    sqlx::query(
        "UPDATE items SET index_number=CASE kind WHEN 'season' THEN 1234 ELSE 5678 END
         WHERE kind IN ('season','episode')",
    )
    .execute(&pool)
    .await?;
    let episode = get(&pool, a.actor, a.item_id).await?.unwrap();
    assert_eq!(episode.key, format!("{series}12345678"));
    Ok(())
}

// #91. Jellyfin 12.4.0 returns the movie UUID as UserData.Key. GMS resume
// pages distinguish editions even when they share item history (#43).
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn movie_keys_identify_the_item_and_resume_keys_identify_the_edition(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (a, _) = viewers(&pool, "movies").await?;
    assert!(progress::report(&pool, a, Event::Start(Some(SECOND))).await?);
    let movie = get(&pool, a.actor, a.item_id).await?.unwrap();
    assert_eq!(movie.key, a.item_id.to_string());
    let page = gms_store::resume::page(&pool, a.actor, &Default::default()).await?;
    assert_eq!(page.items.len(), 1);
    let row = &page.items[0];
    assert_eq!(row.data.item_id, a.item_id);
    assert_eq!(row.data.key, row.edition_id.simple().to_string());
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reset_during_start_keeps_position_and_history_in_the_same_order(
    pool: PgPool,
) -> sqlx::Result<()> {
    reset_race(
        pool,
        "CREATE TRIGGER pause_start AFTER UPDATE ON playback_sessions
                      FOR EACH ROW EXECUTE FUNCTION pause_start()",
    )
    .await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reset_during_start_rechecks_order_after_waiting_for_the_history_row(
    pool: PgPool,
) -> sqlx::Result<()> {
    reset_race(
        pool,
        "CREATE TRIGGER pause_start AFTER INSERT ON user_item_data
                      FOR EACH ROW EXECUTE FUNCTION pause_start()",
    )
    .await
}

async fn reset_race(pool: PgPool, trigger: &'static str) -> sqlx::Result<()> {
    let (a, _) = viewers(&pool, "movies").await?;
    // Pause after the start has assigned its position or play count.
    // A concurrent reset must always clear both.
    sqlx::query(
        "CREATE FUNCTION pause_start() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN PERFORM pg_advisory_xact_lock(45); RETURN NEW; END $$;",
    )
    .execute(&pool)
    .await?;
    sqlx::query(trigger).execute(&pool).await?;
    let mut pause = pool.begin().await?;
    let guard: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM pg_advisory_xact_lock(45)")
        .fetch_one(&mut *pause)
        .await?;
    let db = pool.clone();
    let start =
        tokio::spawn(
            async move { progress::report(&db, a, Event::Start(Some(600 * SECOND))).await },
        );
    let bound = Duration::from_secs(5);
    let writer = timeout(bound, blocked_by(&pool, guard))
        .await
        .expect("start never reached the position update");
    let db = pool.clone();
    let mut reset =
        tokio::spawn(async move { update(&db, a.actor, a.item_id, watched(false)).await });
    let done = tokio::select! {
        result = &mut reset => Some(result),
        result = timeout(bound, blocked_by(&pool, writer)) => {
            result.expect("reset neither finished nor waited for the pending start");
            None
        },
    };
    pause.commit().await?;
    assert!(start.await.unwrap()?);
    let result = match done {
        Some(result) => result,
        None => reset.await,
    }
    .unwrap()?
    .unwrap();
    let current = get(&pool, a.actor, a.item_id).await?.unwrap();
    assert_eq!((current.play_count, current.position_ticks), (0, 0));
    assert_eq!(current, result);
    assert!(current.last_played_date.is_none());
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn history_upgrade_recovers_partial_plays_but_respects_manual_resets(
    pool: PgPool,
) -> sqlx::Result<()> {
    let migrations = sqlx::migrate!();
    migrations.run_to(16, &pool).await?;
    let (a, b) = viewers(&pool, "movies").await?;
    let library = sqlx::query_scalar("SELECT library_id FROM items WHERE id=$1")
        .bind(a.item_id)
        .fetch_one(&pool)
        .await?;
    let mut db = pool.acquire().await?;
    let c = viewer(&mut db, library, a.item_id, a.file_id, 3).await?;
    let d = viewer(&mut db, library, a.item_id, a.file_id, 4).await?;
    let e = viewer(&mut db, library, a.item_id, a.file_id, 5).await?;
    let f = viewer(&mut db, library, a.item_id, a.file_id, 6).await?;
    let g = viewer(&mut db, library, a.item_id, a.file_id, 7).await?;
    drop(db);
    sqlx::query(
        "INSERT INTO user_item_data(user_id,item_id,play_count,reset_confirmation)
        VALUES ($1,$3,1,nextval('playback_confirmation')), ($2,$3,5,NULL)",
    )
    .bind(e.actor)
    .bind(f.actor)
    .bind(a.item_id)
    .execute(&pool)
    .await?;
    for viewer in [a, b, e, f, g] {
        sqlx::query("INSERT INTO playback_sessions(user_id,session_id,item_id,edition_id,file_id,state,position_ticks,confirmation)
            SELECT $1,$2,$3,edition_id,$4,'stopped',19300000000,nextval('playback_confirmation') FROM edition_files WHERE file_id=$4")
          .bind(viewer.actor).bind(viewer.session_id).bind(viewer.item_id).bind(viewer.file_id).execute(&pool).await?;
    }
    sqlx::query("UPDATE playback_sessions SET reset_resume=true, position_ticks=38000000000 WHERE user_id=$1")
        .bind(g.actor).execute(&pool).await?;
    sqlx::query("INSERT INTO user_item_data(user_id,item_id,play_count) VALUES ($1,$2,1)")
        .bind(g.actor)
        .bind(g.item_id)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO user_item_data(user_id,item_id,is_favorite,reset_confirmation)
        VALUES ($1,$2,true,nextval('playback_confirmation'))",
    )
    .bind(b.actor)
    .bind(b.item_id)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO user_item_data(user_id,item_id,play_count) VALUES ($1,$2,5)")
        .bind(c.actor)
        .bind(c.item_id)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO playback_sessions(user_id,session_id,item_id) VALUES ($1,$2,$3)")
        .bind(d.actor)
        .bind(d.session_id)
        .bind(d.item_id)
        .execute(&pool)
        .await?;
    migrations.run(&pool).await?;
    let recovered = get(&pool, a.actor, a.item_id).await?.unwrap();
    assert_eq!(
        (recovered.play_count, recovered.position_ticks),
        (1, 19_300_000_000)
    );
    assert!(!recovered.played && recovered.last_played_date.is_some());
    let reset = get(&pool, b.actor, b.item_id).await?.unwrap();
    assert_eq!((reset.play_count, reset.position_ticks), (0, 0));
    assert!(!reset.played && reset.is_favorite && reset.last_played_date.is_none());
    let watched = get(&pool, c.actor, c.item_id).await?.unwrap();
    assert_eq!(watched.play_count, 5);
    assert!(watched.played && watched.last_played_date.is_none());
    assert_eq!(get(&pool, d.actor, d.item_id).await?.unwrap().play_count, 0);
    for (viewer, expected) in [(g, 1), (e, 2), (f, 6)] {
        let replay = get(&pool, viewer.actor, viewer.item_id).await?.unwrap();
        assert_eq!(replay.play_count, expected);
        assert!(replay.played && replay.last_played_date.is_some());
    }
    Ok(())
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
    let series: Uuid = sqlx::query_scalar("SELECT id FROM items WHERE kind='series'")
        .fetch_one(&pool)
        .await?;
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
            key: format!("{series}002003"),
            likes: None,
            is_favorite: true,
            played: false,
            play_count: 0,
            position_ticks: 0,
            last_played_date: None,
            runtime_ticks: None,
        })
    );
    let others = for_items(&pool, b.actor, &[b.item_id]).await?;
    assert_eq!(others.len(), 1);
    let other = &others[0];
    assert_eq!(other.item_id, b.item_id);
    assert!(other.played && !other.is_favorite);
    assert_eq!((other.play_count, other.position_ticks), (1, 0));
    assert!(other.last_played_date.is_some());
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
    let replayed = get(&pool, a.actor, a.item_id).await?.unwrap();
    assert_eq!(replayed.item_id, a.item_id);
    assert!(replayed.is_favorite && replayed.played);
    assert_eq!((replayed.play_count, replayed.position_ticks), (2, 0));
    assert!(replayed.last_played_date.is_some());
    assert!(progress::resume(&pool, a.actor).await?.is_empty());
    assert_eq!(
        get(&pool, b.actor, b.item_id)
            .await?
            .unwrap()
            .position_ticks,
        SECOND / 2
    );
    let repeated = update(&pool, a.actor, a.item_id, watched(true))
        .await?
        .unwrap();
    assert_eq!(
        repeated,
        UserData {
            runtime_ticks: None,
            ..replayed
        }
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

// #96 T1. Rating a film changes only the signed-in viewer's preference.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ratings_preserve_favorites_watched_status_progress_and_the_other_viewer(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (a, b) = viewers(&pool, "movies").await?;
    set_duration(&pool, 3600).await?;
    update(&pool, a.actor, a.item_id, watched(true)).await?;
    update(&pool, a.actor, a.item_id, favorite(true)).await?;
    assert!(progress::report(&pool, a, Event::Start(None)).await?);
    assert!(progress::report(&pool, a, Event::Stop(Some(1800 * SECOND))).await?);
    let initial = get(&pool, a.actor, a.item_id).await?.unwrap();
    assert!(initial.is_favorite && initial.played);
    assert_eq!(initial.position_ticks, 1800 * SECOND);
    assert_eq!(initial.likes, None);
    let disliked = rate(&pool, b.actor, b.item_id, Some(false)).await?.unwrap();
    assert_eq!(disliked.likes, Some(false));
    let mut expected = initial;
    for likes in [Some(true), Some(false), None, None] {
        let saved = rate(&pool, a.actor, a.item_id, likes).await?.unwrap();
        expected.likes = likes;
        assert_eq!(saved, expected);
        assert_eq!(get(&pool, a.actor, a.item_id).await?, Some(saved));
        assert_eq!(
            for_items(&pool, b.actor, &[b.item_id]).await?,
            std::slice::from_ref(&disliked)
        );
    }
    let favorite = update(&pool, b.actor, b.item_id, favorite(true))
        .await?
        .unwrap();
    assert_eq!(favorite.likes, Some(false));
    let played = update(&pool, b.actor, b.item_id, watched(true))
        .await?
        .unwrap();
    assert_eq!(played.likes, Some(false));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn rating_denied_or_unavailable_items_never_changes_existing_data(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (a, _) = viewers(&pool, "movies").await?;
    let liked = rate(&pool, a.actor, a.item_id, Some(true)).await?.unwrap();
    assert_eq!(liked.likes, Some(true));
    for (deny, allow) in [
        (
            "UPDATE users SET enabled=false",
            "UPDATE users SET enabled=true",
        ),
        (
            "UPDATE media_files SET available=false",
            "UPDATE media_files SET available=true",
        ),
        (
            "DELETE FROM library_grants",
            "INSERT INTO library_grants(user_id,library_id) SELECT u.id,l.id FROM users u CROSS JOIN libraries l",
        ),
    ] {
        sqlx::query(deny).execute(&pool).await?;
        assert!(rate(&pool, a.actor, a.item_id, None).await?.is_none());
        assert!(
            rate(&pool, a.actor, a.item_id, Some(false))
                .await?
                .is_none()
        );
        sqlx::query(allow).execute(&pool).await?;
        assert_eq!(get(&pool, a.actor, a.item_id).await?.as_ref(), Some(&liked));
    }
    Ok(())
}

async fn blocked_by(pool: &PgPool, blocker: i32) -> i32 {
    loop {
        let blocked: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE datname=current_database()
             AND $1 = ANY(pg_blocking_pids(pid))",
        )
        .bind(blocker)
        .fetch_optional(pool)
        .await
        .unwrap();
        if let Some(pid) = blocked {
            return pid;
        }
        tokio::task::yield_now().await;
    }
}

async fn revoke_during_write(
    pool: &PgPool,
    a: Playback,
    write: impl Future<Output = sqlx::Result<Option<UserData>>>,
) -> sqlx::Result<()> {
    // Let the statement see the grant, then hold its target row until revocation.
    let mut tx = pool.begin().await?;
    let guard: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM user_item_data WHERE user_id=$1 AND item_id=$2 FOR UPDATE",
    )
    .bind(a.actor)
    .bind(a.item_id)
    .fetch_one(&mut *tx)
    .await?;
    let (result, library) = tokio::try_join!(write, async {
        timeout(Duration::from_secs(5), blocked_by(pool, guard))
            .await
            .expect("write never reached the history row");
        let library: Uuid =
            sqlx::query_scalar("DELETE FROM library_grants WHERE user_id=$1 RETURNING library_id")
                .bind(a.actor)
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(library)
    })?;
    assert!(result.is_none());
    sqlx::query("INSERT INTO library_grants(user_id,library_id) VALUES ($1,$2)")
        .bind(a.actor)
        .bind(library)
        .execute(pool)
        .await?;
    let restored = get(pool, a.actor, a.item_id).await?.unwrap();
    assert_eq!(restored.likes, Some(true));
    assert!(!restored.is_favorite);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn revocation_rolls_back_a_pending_rating(pool: PgPool) -> sqlx::Result<()> {
    let (a, _) = viewers(&pool, "movies").await?;
    rate(&pool, a.actor, a.item_id, Some(true)).await?.unwrap();
    revoke_during_write(&pool, a, rate(&pool, a.actor, a.item_id, Some(false))).await?;
    revoke_during_write(&pool, a, rate(&pool, a.actor, a.item_id, None)).await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn revocation_rolls_back_a_pending_favorite(pool: PgPool) -> sqlx::Result<()> {
    let (a, _) = viewers(&pool, "movies").await?;
    rate(&pool, a.actor, a.item_id, Some(true)).await?.unwrap();
    revoke_during_write(&pool, a, update(&pool, a.actor, a.item_id, favorite(true))).await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn clearing_an_unrated_item_never_creates_history(pool: PgPool) -> sqlx::Result<()> {
    let (a, _) = viewers(&pool, "movies").await?;
    for _ in 0..2 {
        let data = rate(&pool, a.actor, a.item_id, None).await?.unwrap();
        assert_eq!(data.likes, None);
    }
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM user_item_data")
        .fetch_one(&pool)
        .await?;
    assert_eq!(rows, 0);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_late_grant_cannot_turn_a_skipped_rating_into_success(pool: PgPool) -> sqlx::Result<()> {
    let (a, _) = viewers(&pool, "movies").await?;
    let library: Uuid =
        sqlx::query_scalar("DELETE FROM library_grants WHERE user_id=$1 RETURNING library_id")
            .bind(a.actor)
            .fetch_one(&pool)
            .await?;
    // A statement trigger also fires when the insert has no visible source row.
    sqlx::raw_sql(
        "CREATE FUNCTION pause_rating() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN PERFORM pg_advisory_xact_lock(96); RETURN NULL; END $$;
         CREATE TRIGGER pause_rating AFTER INSERT ON user_item_data
         FOR EACH STATEMENT EXECUTE FUNCTION pause_rating()",
    )
    .execute(&pool)
    .await?;
    let mut tx = pool.begin().await?;
    let guard: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM pg_advisory_xact_lock(96)")
        .fetch_one(&mut *tx)
        .await?;
    let (result, ()) = tokio::try_join!(rate(&pool, a.actor, a.item_id, Some(true)), async {
        timeout(Duration::from_secs(5), blocked_by(&pool, guard))
            .await
            .expect("rating never reached the insert");
        sqlx::query("INSERT INTO library_grants(user_id, library_id) VALUES ($1,$2)")
            .bind(a.actor)
            .bind(library)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    })?;
    assert!(result.is_none());
    assert_eq!(get(&pool, a.actor, a.item_id).await?.unwrap().likes, None);
    Ok(())
}
