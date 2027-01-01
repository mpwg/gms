// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{self, AccountError},
    catalog::{self, Item},
    overview::{self, Stream, load},
    progress::{self, Event, Playback},
    slots,
};
use sqlx::PgPool;
use std::{fs, os::unix::fs::symlink};
use uuid::Uuid;

async fn admin(pool: &PgPool) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ('Robin','admin',true) RETURNING id",
    )
    .fetch_one(pool)
    .await
}

async fn session(pool: &PgPool, actor: Uuid, device: &str) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "WITH device AS (
            INSERT INTO devices(user_id,external_id,name) VALUES ($1,'external-' || $2,$2) RETURNING id)
         INSERT INTO sessions(user_id,device_id,token_digest,expires_at)
         SELECT $1,id,$3,now()+interval '1 hour' FROM device RETURNING id",
    )
    .bind(actor)
    .bind(device)
    .bind(gms_auth::token_digest(device).as_slice())
    .fetch_one(pool)
    .await
}

async fn setup(pool: &PgPool) -> sqlx::Result<(Uuid, Uuid, Playback)> {
    let operator = admin(pool).await?;
    let actor =
        sqlx::query_scalar("INSERT INTO users(username,enabled) VALUES ('Lee',true) RETURNING id")
            .fetch_one(pool)
            .await?;
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Movies','movies') RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    accounts::set_grant(pool, operator, actor, library, true)
        .await
        .unwrap();
    let session_id = session(pool, actor, "Cinema").await?;
    let mut db = pool.acquire().await?;
    let root = catalog::register_root(&mut db, library, "/private-media").await?;
    let item_id = catalog::create_item(&mut db, library, Item::Movie, "Amber").await?;
    let edition = catalog::edition(&mut db, item_id, "Original").await?;
    let file_id = Uuid::new_v4();
    catalog::save_file(&mut db, library, root, file_id, "hidden-name.mkv").await?;
    catalog::link_file(&mut db, edition, file_id).await?;
    Ok((
        operator,
        library,
        Playback {
            actor,
            session_id,
            item_id,
            file_id,
            play_session_id: Uuid::new_v4(),
        },
    ))
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_enabled_admins_see_live_playback_including_gets_before_start(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (operator, library, mut play) = setup(&pool).await?;
    play.play_session_id =
        progress::reserve(&pool, play.actor, play.session_id, play.item_id).await?;
    let empty = load(&pool, operator).await.unwrap();
    assert_eq!((empty.users, empty.active_streams), (2, 0));
    assert!(empty.streams.is_empty());
    assert_eq!(
        empty.libraries,
        [overview::Library {
            id: library,
            name: "Movies".into(),
            kind: "movies".into()
        }]
    );
    let get = slots::Request {
        play_session_id: None,
        ..play.into()
    };
    for _ in 0..2 {
        assert!(slots::admit(&pool, get).await?.is_some());
    }
    let reading = load(&pool, operator).await.unwrap();
    assert_eq!(reading.active_streams, 1);
    assert_eq!(
        reading.streams,
        [Stream {
            username: "Lee".into(),
            device: "Cinema".into(),
            title: "Amber".into(),
            library: "Movies".into(),
            play_session_id: None
        }]
    );
    for outsider in [play.actor, Uuid::new_v4()] {
        assert!(matches!(
            load(&pool, outsider).await,
            Err(AccountError::Forbidden)
        ));
    }
    assert!(progress::report(&pool, play, Event::Start(None)).await?);
    let started = load(&pool, operator).await.unwrap();
    assert_eq!((started.active_streams, started.streams.len()), (1, 1));
    assert_eq!(
        started.streams[0].play_session_id,
        Some(play.play_session_id)
    );
    assert!(progress::report(&pool, play, Event::Stop(None)).await?);
    let stopped = load(&pool, operator).await.unwrap();
    assert_eq!(stopped.active_streams, 0);
    assert!(stopped.streams.is_empty());
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(operator)
        .execute(&pool)
        .await?;
    assert!(matches!(
        load(&pool, operator).await,
        Err(AccountError::Forbidden)
    ));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn expired_and_unauthorized_slots_disappear_without_waiting_for_pruning(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (operator, library, play) = setup(&pool).await?;
    let other = Playback {
        actor: operator,
        session_id: session(&pool, operator, "Screen").await?,
        play_session_id: Uuid::new_v4(),
        ..play
    };
    for player in [play, other] {
        assert!(progress::report(&pool, player, Event::Start(None)).await?);
    }
    assert_eq!(load(&pool, operator).await.unwrap().active_streams, 2);
    accounts::set_grant(&pool, operator, play.actor, library, false)
        .await
        .unwrap();
    let visible = load(&pool, operator).await.unwrap();
    assert_eq!((visible.active_streams, visible.streams.len()), (1, 1));
    assert_eq!(visible.streams[0].username, "Robin");
    accounts::set_grant(&pool, operator, play.actor, library, true)
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET revoked_at=now() WHERE id=$1")
        .bind(play.session_id)
        .execute(&pool)
        .await?;
    assert_eq!(load(&pool, operator).await.unwrap().active_streams, 1);
    sqlx::query("UPDATE playback_slots SET expires_at=now()-interval '1 second' WHERE user_id=$1")
        .bind(operator)
        .execute(&pool)
        .await?;
    let empty = load(&pool, operator).await.unwrap();
    assert_eq!((empty.active_streams, empty.streams.len()), (0, 0));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM playback_slots WHERE expires_at IS NOT NULL"
        )
        .fetch_one(&pool)
        .await?,
        2
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn superseding_progress_does_not_close_a_stream_but_source_or_login_loss_hides_it(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (operator, _, play) = setup(&pool).await?;
    let second = Playback {
        session_id: session(&pool, play.actor, "Tablet").await?,
        play_session_id: Uuid::new_v4(),
        ..play
    };
    for player in [play, second] {
        assert!(progress::report(&pool, player, Event::Start(None)).await?);
    }
    assert_eq!(load(&pool, operator).await.unwrap().active_streams, 2);
    sqlx::query(
        "UPDATE sessions SET created_at=now()-interval '2 hours',
                expires_at=now()-interval '1 hour' WHERE id=$1",
    )
    .bind(second.session_id)
    .execute(&pool)
    .await?;
    let first = load(&pool, operator).await.unwrap();
    assert_eq!(first.active_streams, 1);
    assert_eq!(first.streams[0].play_session_id, Some(play.play_session_id));
    for (available, needs_review, expected) in
        [(false, false, 0), (true, true, 0), (true, false, 1)]
    {
        sqlx::query("UPDATE media_files SET available=$1,needs_review=$2 WHERE id=$3")
            .bind(available)
            .bind(needs_review)
            .bind(play.file_id)
            .execute(&pool)
            .await?;
        assert_eq!(
            load(&pool, operator).await.unwrap().active_streams,
            expected
        );
    }
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(play.actor)
        .execute(&pool)
        .await?;
    let disabled = load(&pool, operator).await.unwrap();
    assert_eq!((disabled.users, disabled.active_streams), (2, 0));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_the_fifty_most_recent_devices_are_displayed_without_truncating_the_count(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (operator, _, play) = setup(&pool).await?;
    for i in 1..=51 {
        let request = slots::Request {
            session_id: session(&pool, play.actor, &i.to_string()).await?,
            play_session_id: None,
            ..play.into()
        };
        assert!(slots::admit(&pool, request).await?.is_some());
    }
    // Use fixed relative ages instead of waiting for distinct clock readings.
    sqlx::query(
        "UPDATE playback_slots p
         SET expires_at=now()+interval '30 seconds'+d.name::int*interval '1 second'
         FROM sessions s JOIN devices d ON d.id=s.device_id WHERE p.session_id=s.id",
    )
    .execute(&pool)
    .await?;
    let page = load(&pool, operator).await.unwrap();
    assert_eq!(page.active_streams, 51);
    assert_eq!(page.streams.len(), 50);
    for (row, n) in page.streams.iter().zip((2..=51).rev()) {
        assert_eq!(row.device, n.to_string());
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn overview_remains_readable_while_the_same_admin_publishes_a_scan(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (operator, library, _) = setup(&pool).await?;
    let mut scan = pool.begin().await?;
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(operator)
        .fetch_one(&mut *scan)
        .await?;
    sqlx::query(
        "WITH roots AS (
            UPDATE media_roots SET scan_generation=scan_generation+1 WHERE library_id=$1
            RETURNING id, scan_generation)
         INSERT INTO scan_incidents(root_id, generation, rejected_containers, symbolic_links)
         SELECT id, scan_generation, 1, 0 FROM roots",
    )
    .bind(library)
    .execute(&mut *scan)
    .await?;

    let before = tokio::time::timeout(std::time::Duration::from_secs(5), load(&pool, operator))
        .await
        .expect("overview blocked on the scan's administrator lock")
        .unwrap();
    assert_eq!(before.users, 2);
    assert!(before.incidents.is_empty());
    scan.commit().await?;
    let after = load(&pool, operator).await.unwrap();
    assert_eq!(after.incidents.len(), 1);
    assert!(after.incidents[0].current);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn scan_reports_retain_the_last_incident_and_distinguish_a_clean_retry(
    pool: PgPool,
) -> sqlx::Result<()> {
    let operator = admin(&pool).await?;
    let empty = load(&pool, operator).await.unwrap();
    assert!(empty.libraries.is_empty() && empty.incidents.is_empty());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Shows','shows') RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    let root = catalog::register_root(&mut *pool.acquire().await?, library, path.to_str().unwrap())
        .await?;
    fs::write(path.join("damaged.mkv"), b"incomplete").unwrap();
    fs::write(path.join("damaged.mp4"), b"incomplete").unwrap();
    symlink("damaged.mkv", path.join("shortcut.mkv")).unwrap();
    gms_store::scan::scan_root(&pool, operator, root)
        .await
        .unwrap();
    let after = load(&pool, operator).await.unwrap();
    assert_eq!(after.incidents.len(), 1);
    let incident = &after.incidents[0];
    assert_eq!(incident.library, "Shows");
    assert_eq!(
        (incident.rejected_containers, incident.symbolic_links),
        (2, 1)
    );
    assert!(incident.current);
    assert!(incident.recorded_at.contains('T') && incident.recorded_at.ends_with('Z'));
    for file in ["damaged.mkv", "damaged.mp4", "shortcut.mkv"] {
        fs::remove_file(path.join(file)).unwrap();
    }
    gms_store::scan::scan_root(&pool, operator, root)
        .await
        .unwrap();
    let clean = load(&pool, operator).await.unwrap();
    assert_eq!(clean.incidents.len(), 1);
    assert!(!clean.incidents[0].current);
    assert_eq!(clean.incidents[0].recorded_at, incident.recorded_at);
    Ok(())
}
