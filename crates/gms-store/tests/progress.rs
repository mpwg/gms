// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    catalog::{self, Item},
    progress::{Event, Playback, Position, last, ping, report, reserve, resume},
    scan::scan_root,
    sessions,
};
use sqlx::{PgConnection, PgPool};
use std::time::{Duration, Instant};
use uuid::Uuid;

const SECOND: i64 = 10_000_000;
const MINUTE: i64 = 60 * SECOND;

async fn login(db: &mut PgConnection, actor: Uuid, device: u8) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "WITH hardware AS (
             INSERT INTO devices(user_id, external_id, name) VALUES ($1, $2, $2) RETURNING id
         )
         INSERT INTO sessions(user_id, device_id, token_digest, expires_at)
         SELECT $1, id, $3, now() + interval '1 day' FROM hardware RETURNING id",
    )
    .bind(actor)
    .bind(format!("Player {device}"))
    .bind(gms_auth::token_digest(&format!("{device:064x}")).as_slice())
    .fetch_one(db)
    .await
}

async fn source(
    db: &mut PgConnection,
    library: Uuid,
    item: Uuid,
    name: &str,
    file: Uuid,
) -> sqlx::Result<Uuid> {
    let root = catalog::register_root(db, library, "/shows").await?;
    let cut = catalog::edition(db, item, name).await?;
    catalog::save_file(db, library, root, file, &format!("{name}.mkv")).await?;
    catalog::link_file(db, cut, file).await?;
    Ok(cut)
}

async fn fixture(pool: &PgPool) -> sqlx::Result<(Playback, Uuid, Uuid)> {
    let mut db = pool.acquire().await?;
    let actor = sqlx::query_scalar(
        "INSERT INTO users(username,enabled) VALUES ('Robin',true) RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    let session_id = login(&mut db, actor, 1).await?;
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Library','shows') RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    sqlx::query("INSERT INTO library_grants(user_id,library_id) VALUES ($1,$2)")
        .bind(actor)
        .bind(library)
        .execute(&mut *db)
        .await?;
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
    let item_id = catalog::create_item(
        &mut db,
        library,
        Item::Episode {
            season_id,
            number: 1,
        },
        "Harbor",
    )
    .await?;
    let file_id = Uuid::from_u128(11);
    let cut = source(&mut db, library, item_id, "Broadcast", file_id).await?;
    Ok((
        Playback {
            actor,
            session_id,
            play_session_id: Uuid::from_u128(1),
            item_id,
            file_id,
        },
        cut,
        library,
    ))
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn late_progress_and_repeated_stop_preserve_one_completed_playback(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (play, edition_id, _) = fixture(&pool).await?;
    assert!(report(&pool, play, Event::Start(None)).await?);
    for event in [
        Event::Stop(Some(18 * MINUTE)),
        Event::Progress(22 * MINUTE),
        Event::Stop(Some(18 * MINUTE)),
    ] {
        assert!(report(&pool, play, event).await?);
        assert_eq!(
            resume(&pool, play.actor).await?,
            [Position {
                item_id: play.item_id,
                file_id: play.file_id,
                edition_id,
                position_ticks: 18 * MINUTE,
            }]
        );
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM playback_sessions WHERE state = 'stopped'")
            .fetch_one(&pool)
            .await?;
    assert_eq!(count, 1);
    Ok(())
}

async fn restart(pool: &PgPool) -> sqlx::Result<PgPool> {
    let options = pool.connect_options().as_ref().clone();
    pool.close().await;
    let reopened = PgPool::connect_with(options).await?;
    gms_store::initialize(&reopened).await?;
    Ok(reopened)
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn confirmed_seek_survives_stop_and_reinitialization(pool: PgPool) -> sqlx::Result<()> {
    let (play, edition_id, _) = fixture(&pool).await?;
    for event in [
        Event::Start(None),
        Event::Progress(24 * MINUTE),
        Event::Progress(14 * MINUTE),
        Event::Start(Some(24 * MINUTE)),
        Event::Stop(None),
    ] {
        assert!(report(&pool, play, event).await?);
    }
    let reopened = restart(&pool).await?;
    let saved = last(&reopened, play.actor, play.item_id).await?.unwrap();
    assert_eq!(saved.edition_id, edition_id);
    assert_eq!(saved.position_ticks, 14 * MINUTE);
    reopened.close().await;
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn new_device_keeps_resume_until_progress_and_supersedes_old_stops(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (old, _, _) = fixture(&pool).await?;
    let new = Playback {
        session_id: login(&mut *pool.acquire().await?, old.actor, 2).await?,
        play_session_id: Uuid::from_u128(2),
        ..old
    };
    assert!(report(&pool, old, Event::Start(Some(10 * MINUTE))).await?);
    assert!(report(&pool, new, Event::Start(Some(0))).await?);
    assert_eq!(
        resume(&pool, old.actor).await?[0].position_ticks,
        10 * MINUTE
    );
    assert!(report(&pool, new, Event::Progress(16 * MINUTE)).await?);
    assert!(report(&pool, old, Event::Stop(Some(30 * MINUTE))).await?);
    let saved = resume(&pool, new.actor).await?;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].position_ticks, 16 * MINUTE);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reservations_and_reused_ids_cannot_cross_devices_or_accounts(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (mut play, _, _) = fixture(&pool).await?;
    play.play_session_id = reserve(&pool, play.actor, play.session_id, play.item_id).await?;
    let mut db = pool.acquire().await?;
    let actor = sqlx::query_scalar(
        "INSERT INTO users(username,enabled,role) VALUES ('Lee',true,'admin') RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    let other = Playback {
        actor,
        session_id: login(&mut db, actor, 2).await?,
        ..play
    };
    let device = Playback {
        session_id: login(&mut db, play.actor, 3).await?,
        ..play
    };
    drop(db);
    for denied in [other, device, Playback { actor, ..play }] {
        assert!(!report(&pool, denied, Event::Start(None)).await?);
    }
    assert!(report(&pool, play, Event::Start(Some(14 * MINUTE))).await?);
    assert!(ping(&pool, play.actor, play.session_id, play.play_session_id).await?);
    for denied in [other, device, Playback { actor, ..play }] {
        assert!(!report(&pool, denied, Event::Progress(20 * MINUTE)).await?);
        assert!(
            !ping(
                &pool,
                denied.actor,
                denied.session_id,
                denied.play_session_id
            )
            .await?
        );
    }
    assert_eq!(
        resume(&pool, play.actor).await?[0].position_ticks,
        14 * MINUTE
    );
    assert!(resume(&pool, actor).await?.is_empty());
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn each_account_and_cut_keeps_its_own_position(pool: PgPool) -> sqlx::Result<()> {
    let (a, first, library) = fixture(&pool).await?;
    let mut db = pool.acquire().await?;
    let b = Playback {
        file_id: Uuid::from_u128(12),
        play_session_id: Uuid::from_u128(2),
        ..a
    };
    let second = source(&mut db, library, a.item_id, "Extended", b.file_id).await?;
    let actor = sqlx::query_scalar(
        "INSERT INTO users(username,enabled,role) VALUES ('Lee',true,'admin') RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    let other = Playback {
        actor,
        session_id: login(&mut db, actor, 2).await?,
        play_session_id: Uuid::from_u128(3),
        ..a
    };
    drop(db);

    for (play, minutes) in [(a, 10), (b, 20), (other, 30)] {
        assert!(report(&pool, play, Event::Start(Some(minutes * MINUTE))).await?);
    }
    assert!(
        !report(
            &pool,
            Playback {
                file_id: b.file_id,
                ..a
            },
            Event::Progress(0)
        )
        .await?
    );
    assert!(report(&pool, a, Event::Progress(12 * MINUTE)).await?);
    let saved = resume(&pool, a.actor).await?;
    assert_eq!(
        saved
            .iter()
            .map(|p| (p.edition_id, p.position_ticks))
            .collect::<Vec<_>>(),
        [(first, 12 * MINUTE), (second, 20 * MINUTE)]
    );
    assert_eq!(last(&pool, a.actor, a.item_id).await?, Some(saved[0]));
    assert!(report(&pool, a, Event::Progress(0)).await?);
    assert_eq!(resume(&pool, a.actor).await?, [saved[1]]);
    assert_eq!(
        last(&pool, a.actor, a.item_id)
            .await?
            .unwrap()
            .position_ticks,
        0
    );
    let theirs = resume(&pool, other.actor).await?;
    assert_eq!(theirs.len(), 1);
    assert_eq!(theirs[0].position_ticks, 30 * MINUTE);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reports_recheck_the_login_grant_and_available_file(pool: PgPool) -> sqlx::Result<()> {
    let (play, _, library) = fixture(&pool).await?;
    assert!(!report(&pool, play, Event::Progress(10)).await?);
    assert!(report(&pool, play, Event::Start(Some(10))).await?);
    assert!(!report(&pool, play, Event::Progress(-1)).await?);
    sqlx::query("UPDATE media_files SET available=false")
        .execute(&pool)
        .await?;
    assert!(!report(&pool, play, Event::Progress(20)).await?);
    assert!(!ping(&pool, play.actor, play.session_id, play.play_session_id).await?);
    assert!(resume(&pool, play.actor).await?.is_empty());
    sqlx::query("UPDATE media_files SET available=true")
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM library_grants")
        .execute(&pool)
        .await?;
    assert!(!report(&pool, play, Event::Progress(30)).await?);
    assert!(!ping(&pool, play.actor, play.session_id, play.play_session_id).await?);
    assert!(last(&pool, play.actor, play.item_id).await?.is_none());
    sqlx::query("INSERT INTO library_grants(user_id, library_id) VALUES ($1,$2)")
        .bind(play.actor)
        .bind(library)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE sessions SET revoked_at=now()")
        .execute(&pool)
        .await?;
    assert!(!report(&pool, play, Event::Stop(Some(40))).await?);
    assert!(!ping(&pool, play.actor, play.session_id, play.play_session_id).await?);
    assert_eq!(resume(&pool, play.actor).await?[0].position_ticks, 10);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn stop_during_scan_is_visible_on_another_device_and_after_restart(
    pool: PgPool,
) -> sqlx::Result<()> {
    const STOP: i64 = 32 * MINUTE + 10 * SECOND;
    const TIMEOUT: Duration = Duration::from_secs(5);
    let (mut play, edition, library) = fixture(&pool).await?;
    sqlx::query("UPDATE users SET role='admin' WHERE id=$1")
        .bind(play.actor)
        .execute(&pool)
        .await?;
    login(&mut *pool.acquire().await?, play.actor, 2).await?;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap();
    // ISO media movie header with a 40 minute duration.
    let mut movie = b"\0\0\0\x14ftypisom\0\0\0\0isom\0\0\0\x74moov\0\0\0\x6cmvhd".to_vec();
    movie.extend([0; 12]);
    movie.extend(1000_u32.to_be_bytes());
    movie.extend(2_400_000_u32.to_be_bytes());
    movie.extend([0; 80]);
    std::fs::write(path.join("Episode.mp4"), movie).unwrap();
    let root = catalog::register_root(&mut *pool.acquire().await?, library, path.to_str().unwrap())
        .await?;
    scan_root(&pool, play.actor, root).await.unwrap();
    play.file_id = sqlx::query_scalar("SELECT id FROM media_files WHERE root_id = $1")
        .bind(root)
        .fetch_one(&pool)
        .await?;
    catalog::link_file(&mut *pool.acquire().await?, edition, play.file_id).await?;
    assert!(report(&pool, play, Event::Start(None)).await?);

    // Hold the real rescan at the file update until the other device has read the stop.
    let mut guard = pool.begin().await?;
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM media_files WHERE id=$1 FOR NO KEY UPDATE",
    )
    .bind(play.file_id)
    .fetch_one(&mut *guard)
    .await?;
    let scan_pool = pool.clone();
    let scan = tokio::spawn(async move { scan_root(&scan_pool, play.actor, root).await });
    tokio::time::timeout(TIMEOUT, async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database()
                AND $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(pid)
        .fetch_one(&pool)
        .await
        .unwrap()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("rescan did not reach the file update");
    let begin = Instant::now();
    assert!(
        tokio::time::timeout(TIMEOUT, report(&pool, play, Event::Stop(Some(STOP))))
            .await
            .expect("stop waited for the rescan")?
    );
    eprintln!(
        "Stop acknowledged during full scan in {:?}",
        begin.elapsed()
    );
    let device = sessions::resolve(&pool, &format!("{:064x}", 2), Some("Player 2"))
        .await
        .unwrap();
    assert_ne!(play.session_id, device.id);
    let saved = resume(&pool, device.user_id).await?;
    assert_eq!(saved[0].position_ticks, STOP);
    assert_eq!(saved[0].file_id, play.file_id);
    guard.commit().await?;
    scan.await.unwrap().unwrap();
    let reopened = restart(&pool).await?;
    assert_eq!(resume(&reopened, device.user_id).await?, saved);
    reopened.close().await;
    Ok(())
}
