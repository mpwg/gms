// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts,
    active_sessions::{Active, list},
    catalog::{self, Item},
    progress::{
        Event, PlayMethod, Playback, PlayerState, StopOutcome, last, report, report_player,
        reserve, stop_outcome,
    },
    sessions::{self, Session},
    slots,
};
use sqlx::PgPool;
use uuid::Uuid;

async fn login(pool: &PgPool, username: &str, device: &str) -> sqlx::Result<Session> {
    let token = format!("{device:0>64}");
    sqlx::query(
        "WITH device AS (
             INSERT INTO devices(user_id,external_id,name)
             SELECT id,$2,$2 FROM users WHERE username=$1 RETURNING user_id,id
         )
         INSERT INTO sessions(user_id,device_id,token_digest,expires_at)
         SELECT user_id,id,$3,now()+interval '1 hour' FROM device",
    )
    .bind(username)
    .bind(device)
    .bind(gms_auth::token_digest(&token).as_slice())
    .execute(pool)
    .await?;
    Ok(sessions::resolve(pool, &token, Some(device)).await.unwrap())
}

async fn movie(
    pool: &PgPool,
    library: Uuid,
    session: &Session,
    name: &str,
    number: u128,
) -> sqlx::Result<Playback> {
    let mut db = pool.acquire().await?;
    let root = catalog::register_root(&mut db, library, "/movies").await?;
    let item_id = catalog::create_item(&mut db, library, Item::Movie, name).await?;
    let edition = catalog::edition(&mut db, item_id, "Original").await?;
    let file_id = Uuid::from_u128(100 + number);
    catalog::save_file(&mut db, library, root, file_id, &format!("{number}.mkv")).await?;
    catalog::link_file(&mut db, edition, file_id).await?;
    Ok(Playback {
        actor: session.user_id,
        session_id: session.id,
        play_session_id: Uuid::from_u128(number),
        item_id,
        file_id,
    })
}

async fn setup(pool: &PgPool) -> sqlx::Result<(Session, Uuid, Playback)> {
    sqlx::query(
        "INSERT INTO users(username,role,enabled)
         VALUES ('Owner','admin',true),('Viewer','user',true)",
    )
    .execute(pool)
    .await?;
    let tv = login(pool, "Viewer", "tv").await?;
    let library = sqlx::query_scalar(
        "WITH library AS (
             INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id
         )
         INSERT INTO library_grants(user_id,library_id) SELECT $1,id FROM library RETURNING library_id",
    )
    .bind(tv.user_id)
    .fetch_one(pool)
    .await?;
    let play = movie(pool, library, &tv, "Amber", 1).await?;
    Ok((tv, library, play))
}

async fn screen(pool: &PgPool, actor: &Session) -> Active {
    let mut sessions = list(pool, actor, Some("tv"), 0).await.unwrap();
    assert_eq!(sessions.len(), 1);
    sessions.pop().unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_the_first_authorized_stop_signals_a_user_data_change(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (tv, _, play) = setup(&pool).await?;
    let other = Playback {
        session_id: login(&pool, "Viewer", "phone").await?.id,
        ..play
    };
    assert!(report(&pool, play, Event::Start(Some(11))).await?);
    let player = PlayerState::default();
    assert_eq!(
        stop_outcome(&pool, other.into(), Some(12), player, false).await?,
        StopOutcome::Rejected
    );
    assert_eq!(
        stop_outcome(&pool, play.into(), Some(13), player, false).await?,
        StopOutcome::Updated
    );
    assert_eq!(
        stop_outcome(&pool, play.into(), Some(14), player, false).await?,
        StopOutcome::Unchanged
    );
    assert_eq!(
        last(&pool, tv.user_id, play.item_id)
            .await?
            .unwrap()
            .position_ticks,
        13
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn superseded_stops_do_not_signal_user_data_changes(pool: PgPool) -> sqlx::Result<()> {
    let (_, _, old) = setup(&pool).await?;
    let current = Playback {
        play_session_id: Uuid::from_u128(2),
        ..old
    };
    assert!(report(&pool, old, Event::Start(None)).await?);
    assert!(report(&pool, current, Event::Start(Some(11))).await?);
    let player = PlayerState::default();
    assert_eq!(
        stop_outcome(&pool, old.into(), Some(40), player, false).await?,
        StopOutcome::Unchanged
    );
    assert_eq!(
        stop_outcome(&pool, current.into(), None, player, false).await?,
        StopOutcome::Updated
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn stops_before_start_do_not_signal_user_data_changes(pool: PgPool) -> sqlx::Result<()> {
    let (_, _, play) = setup(&pool).await?;
    let selected = Playback {
        play_session_id: reserve(&pool, play.actor, play.session_id, play.item_id).await?,
        ..play
    };
    let player = PlayerState::default();
    assert_eq!(
        stop_outcome(&pool, selected.into(), None, player, false).await?,
        StopOutcome::Rejected
    );
    assert_eq!(
        stop_outcome(&pool, selected.into(), None, player, true).await?,
        StopOutcome::Unchanged
    );
    slots::admit(&pool, play.into()).await?.unwrap();
    assert_eq!(
        stop_outcome(&pool, play.into(), None, player, false).await?,
        StopOutcome::Unchanged
    );
    let active = Playback {
        play_session_id: Uuid::from_u128(2),
        ..play
    };
    assert!(report(&pool, active, Event::Start(None)).await?);
    assert_eq!(
        stop_outcome(&pool, active.into(), None, player, true).await?,
        StopOutcome::Updated
    );
    Ok(())
}

// Jellyfin 12.4.0 GET /Sessions exposes the item, source and current report
// between Playing and Stopped. A reservation alone is not a start.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_started_playback_exposes_the_current_item_and_progress(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (tv, _, play) = setup(&pool).await?;
    assert!(screen(&pool, &tv).await.playing.is_none());
    slots::admit(&pool, play.into()).await?.unwrap();
    assert!(screen(&pool, &tv).await.playing.is_none());
    assert!(report(&pool, play, Event::Start(None)).await?);
    let first = screen(&pool, &tv).await.playing.expect("started movie");
    assert_eq!(first.item_id, play.item_id);
    assert_eq!(first.file_id, play.file_id);
    assert_eq!(first.name, "Amber");
    assert_eq!(first.kind, "movie");
    assert_eq!(first.position_ticks, None);
    assert_eq!(first.state.0, PlayerState::default());

    let player = PlayerState {
        can_seek: true,
        is_paused: true,
        is_muted: false,
        play_method: Some(PlayMethod::DirectPlay),
    };
    assert!(report_player(&pool, play.into(), Event::Progress(9_000_000), player).await?);
    let paused = screen(&pool, &tv).await.playing.unwrap();
    assert_eq!(paused.position_ticks, Some(9_000_000));
    assert!(paused.state.can_seek && paused.state.is_paused && !paused.state.is_muted);
    assert_eq!(paused.state.play_method, Some(PlayMethod::DirectPlay));

    assert!(report(&pool, play, Event::Stop(None)).await?);
    let stopped = screen(&pool, &tv).await;
    assert!(stopped.playing.is_none());
    assert_eq!(stopped.last_playback.as_ref(), Some(&stopped.last_activity));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn both_viewer_and_admin_depend_on_the_players_current_access(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (tv, library, play) = setup(&pool).await?;
    let owner = login(&pool, "Owner", "tablet").await?;
    assert!(report(&pool, play, Event::Start(Some(17))).await?);
    assert_eq!(
        screen(&pool, &owner).await.playing.unwrap().item_id,
        play.item_id
    );

    for granted in [false, true] {
        accounts::set_grant(&pool, owner.user_id, tv.user_id, library, granted)
            .await
            .unwrap();
        for actor in [&tv, &owner] {
            let session = screen(&pool, actor).await;
            assert_eq!(
                session.playing.is_some(),
                granted,
                "reader {}",
                actor.username
            );
            assert!(session.last_playback.is_some());
        }
    }

    for (available, needs_review, visible) in [
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        sqlx::query("UPDATE media_files SET available=$1, needs_review=$2")
            .bind(available)
            .bind(needs_review)
            .execute(&pool)
            .await?;
        for actor in [&tv, &owner] {
            assert_eq!(
                screen(&pool, actor).await.playing.is_some(),
                visible,
                "reader {}, available={available}, review={needs_review}",
                actor.username
            );
        }
    }
    sqlx::query("UPDATE edition_files SET retired=true")
        .execute(&pool)
        .await?;
    for actor in [&tv, &owner] {
        assert!(screen(&pool, actor).await.playing.is_none());
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn expired_progress_cannot_borrow_a_new_download_or_a_different_slot(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (tv, library, play) = setup(&pool).await?;
    let phone = login(&pool, "Viewer", "phone").await?;
    let other = movie(&pool, library, &phone, "Ocean", 2).await?;
    sqlx::query("UPDATE users SET max_streams=1")
        .execute(&pool)
        .await?;
    assert!(report(&pool, play, Event::Start(Some(15))).await?);
    assert!(!report(&pool, other, Event::Start(Some(42))).await?);
    let denied = Playback {
        session_id: phone.id,
        ..play
    };
    assert!(!report(&pool, denied, Event::Stop(Some(18))).await?);
    let last = screen(&pool, &phone).await;
    assert_eq!(last.playing.unwrap().position_ticks, Some(15));
    assert!(
        list(&pool, &tv, Some("phone"), 0).await.unwrap()[0]
            .playing
            .is_none()
    );

    sqlx::query("UPDATE playback_slots SET expires_at=now()-interval '1 second'")
        .execute(&pool)
        .await?;
    let expired = screen(&pool, &phone).await;
    assert!(expired.playing.is_none());
    assert_eq!(expired.last_playback, last.last_playback);
    assert_eq!(expired.last_activity, last.last_activity);
    let anonymous = slots::Request {
        play_session_id: None,
        ..play.into()
    };
    let transfer = slots::admit_download(&pool, anonymous).await?.unwrap();
    assert!(screen(&pool, &phone).await.playing.is_none());
    slots::fail(&pool, &transfer).await?;
    let lease = slots::admit(&pool, anonymous).await?.unwrap();
    assert!(screen(&pool, &phone).await.playing.is_none());
    slots::fail(&pool, &lease).await?;
    assert!(report(&pool, other, Event::Start(Some(49))).await?);
    assert!(screen(&pool, &phone).await.playing.is_none());
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_live_slot_for_another_login_or_file_cannot_validate_a_report(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (tv, library, play) = setup(&pool).await?;
    let phone = login(&pool, "Viewer", "phone").await?;
    let other = movie(&pool, library, &tv, "Ocean", 2).await?;
    assert!(report(&pool, play, Event::Start(None)).await?);
    assert!(screen(&pool, &phone).await.playing.is_some());
    sqlx::query("UPDATE playback_slots SET session_id=$1")
        .bind(phone.id)
        .execute(&pool)
        .await?;
    assert!(
        list(&pool, &phone, None, 0)
            .await
            .unwrap()
            .iter()
            .all(|s| s.playing.is_none())
    );

    // Even a second file on the same edition cannot validate the original report.
    let edition = catalog::edition(&mut *pool.acquire().await?, play.item_id, "Original").await?;
    catalog::link_file(&mut *pool.acquire().await?, edition, other.file_id).await?;
    sqlx::query("UPDATE playback_slots SET session_id=$1,file_id=$2")
        .bind(tv.id)
        .bind(other.file_id)
        .execute(&pool)
        .await?;
    assert!(screen(&pool, &tv).await.playing.is_none());
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn each_login_has_one_latest_active_report_even_when_devices_change_items(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (tv, library, amber) = setup(&pool).await?;
    let phone = login(&pool, "Viewer", "phone").await?;
    let ocean = movie(&pool, library, &phone, "Ocean", 2).await?;
    assert!(report(&pool, amber, Event::Start(Some(11))).await?);
    assert!(report(&pool, ocean, Event::Start(Some(22))).await?);
    sqlx::raw_sql(
        "UPDATE sessions SET created_at='2024-01-01 10:00:00+00';
         UPDATE playback_sessions SET last_seen_at='2024-01-01 10:01:00+00'",
    )
    .execute(&pool)
    .await?;
    let both = list(&pool, &tv, None, 0).await.unwrap();
    assert_eq!(both.len(), 2);
    assert!(both[0].id < both[1].id);
    for login in both {
        let playing = login.playing.unwrap();
        if login.id == tv.id {
            assert_eq!(
                (playing.item_id, playing.position_ticks),
                (amber.item_id, Some(11))
            );
        } else {
            assert_eq!(login.id, phone.id);
            assert_eq!(
                (playing.item_id, playing.position_ticks),
                (ocean.item_id, Some(22))
            );
        }
    }

    // The superseded phone can still hold its lease for a range request.
    let moved = Playback {
        session_id: tv.id,
        play_session_id: Uuid::from_u128(3),
        ..ocean
    };
    assert!(report(&pool, moved, Event::Start(Some(33))).await?);
    let after = list(&pool, &phone, None, 0).await.unwrap();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].id, tv.id);
    assert_eq!(after[0].playing.as_ref().unwrap().position_ticks, Some(33));
    assert_eq!(after[1].id, phone.id);
    assert!(after[1].playing.is_none());
    sqlx::query("UPDATE playback_sessions SET last_seen_at=now()")
        .execute(&pool)
        .await?;
    assert_eq!(
        screen(&pool, &phone).await.playing.unwrap().item_id,
        amber.item_id
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn the_same_live_item_uses_each_readers_catalog_language(pool: PgPool) -> sqlx::Result<()> {
    use gms_store::metadata::{self, Field, Provider, Translation};
    let (viewer, library, play) = setup(&pool).await?;
    let owner = login(&pool, "Owner", "admin").await?;
    metadata::configure(&pool, owner.user_id, library, "en", &[], &[Provider::Tmdb])
        .await
        .unwrap();
    metadata::set_language(&pool, viewer.user_id, Some("de"))
        .await
        .unwrap();
    metadata::ingest(
        &pool,
        owner.user_id,
        play.item_id,
        Provider::Tmdb,
        &[
            Translation {
                language: "de",
                field: Field::Title,
                value: "Bernstein",
            },
            Translation {
                language: "en",
                field: Field::Title,
                value: "Amber Road",
            },
        ],
    )
    .await
    .unwrap();
    assert!(report(&pool, play, Event::Start(None)).await?);
    for (actor, expected) in [(&viewer, "Bernstein"), (&owner, "Amber Road")] {
        let row = list(&pool, actor, Some("tv"), 0)
            .await
            .unwrap()
            .pop()
            .unwrap();
        let now = row.playing.unwrap();
        assert_eq!(now.item_id, play.item_id);
        assert_eq!(now.name, expected);
    }
    Ok(())
}
