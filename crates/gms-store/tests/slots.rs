// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    catalog::{self, Item},
    progress::{self, Event, Playback, report},
    slots::{self, Request},
};
use sqlx::PgPool;
use uuid::Uuid;

async fn players(pool: &PgPool, maximum: Option<i32>) -> sqlx::Result<[Playback; 3]> {
    let mut db = pool.acquire().await?;
    let actor = sqlx::query_scalar(
        "INSERT INTO users(username,enabled,max_streams) VALUES ('Viewer',true,$1) RETURNING id",
    )
    .bind(maximum)
    .fetch_one(&mut *db)
    .await?;
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Movies','movies') RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    sqlx::query("INSERT INTO library_grants(user_id,library_id) VALUES ($1,$2)")
        .bind(actor)
        .bind(library)
        .execute(&mut *db)
        .await?;
    let root = catalog::register_root(&mut db, library, "/movies").await?;
    let mut result = Vec::new();
    for device in ["Home", "Remote", "Tablet"] {
        let session_id = sqlx::query_scalar(
            "WITH device AS (
               INSERT INTO devices(user_id,external_id,name) VALUES ($1,$2,$2) RETURNING id)
             INSERT INTO sessions(user_id,device_id,token_digest,expires_at)
             SELECT $1,id,$3,now()+interval '1 hour' FROM device RETURNING id",
        )
        .bind(actor)
        .bind(device)
        .bind(gms_auth::token_digest(device).as_slice())
        .fetch_one(&mut *db)
        .await?;
        let item_id = catalog::create_item(&mut db, library, Item::Movie, device).await?;
        let edition = catalog::edition(&mut db, item_id, "Original").await?;
        let file_id = Uuid::new_v4();
        catalog::save_file(&mut db, library, root, file_id, &format!("{device}.mkv")).await?;
        catalog::link_file(&mut db, edition, file_id).await?;
        result.push(Playback {
            actor,
            session_id,
            play_session_id: Uuid::new_v4(),
            item_id,
            file_id,
        });
    }
    Ok(result.try_into().unwrap())
}

async fn race(pool: &PgPool, a: Playback, b: Playback) -> sqlx::Result<Playback> {
    let (one, two) = tokio::try_join!(
        report(pool, a, Event::Start(None)),
        report(pool, b, Event::Start(None))
    )?;
    assert_ne!(one, two, "exactly one start should get the remaining slot");
    Ok(if one { a } else { b })
}

fn direct(play: Playback) -> Request {
    Request {
        actor: play.actor,
        session_id: play.session_id,
        item_id: play.item_id,
        file_id: play.file_id,
        play_session_id: Some(play.play_session_id),
    }
}

// #6. Plezy 2.26.0 on Linux omits PlaySessionId from the GET and reports.
fn anonymous(play: Playback) -> Request {
    Request {
        play_session_id: None,
        ..direct(play)
    }
}

async fn start(pool: &PgPool, play: Playback) -> sqlx::Result<bool> {
    report(pool, play, Event::Start(None)).await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn concurrent_anonymous_starts_count_once_and_keep_the_get_failure_handle(
    pool: PgPool,
) -> sqlx::Result<()> {
    let [play, next, _] = players(&pool, Some(1)).await?;
    let request = anonymous(play);
    let lease = slots::admit(&pool, request).await?.unwrap();
    let starts = tokio::try_join!(
        report(&pool, request, Event::Start(None)),
        report(&pool, request, Event::Start(None))
    )?;
    assert_eq!(starts, (true, true));
    let data = gms_store::user_data::get(&pool, play.actor, play.item_id)
        .await?
        .unwrap();
    assert_eq!(data.play_count, 1);
    assert!(!start(&pool, next).await?);
    slots::fail(&pool, &lease).await?;
    assert!(start(&pool, next).await?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn anonymous_start_requires_a_live_get_from_the_same_login(pool: PgPool) -> sqlx::Result<()> {
    let [play, other, _] = players(&pool, None).await?;
    let request = anonymous(play);
    let wrong = Request {
        session_id: other.session_id,
        ..request
    };
    let begin = Event::Start(None);
    progress::reserve(&pool, play.actor, play.session_id, play.item_id).await?;
    assert!(!report(&pool, request, begin).await?);
    slots::admit(&pool, request).await?.unwrap();
    assert!(!report(&pool, wrong, begin).await?);
    sqlx::query("UPDATE playback_slots SET expires_at=clock_timestamp()-interval '1 second'")
        .execute(&pool)
        .await?;
    assert!(!report(&pool, request, begin).await?);
    slots::admit(&pool, request).await?.unwrap();
    assert!(report(&pool, request, begin).await?);
    assert!(!report(&pool, wrong, Event::Progress(8)).await?);
    assert!(!report(&pool, wrong, Event::Stop(Some(9))).await?);
    assert!(report(&pool, request, Event::Progress(10)).await?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn late_anonymous_reports_cannot_claim_a_new_get_or_a_named_playback(
    pool: PgPool,
) -> sqlx::Result<()> {
    let [play, next, _] = players(&pool, Some(1)).await?;
    let request = anonymous(play);
    slots::admit(&pool, request).await?.unwrap();
    assert!(report(&pool, request, Event::Start(None)).await?);
    assert!(report(&pool, request, Event::Stop(Some(12))).await?);
    let lease = slots::admit(&pool, request).await?.unwrap();
    assert!(!report(&pool, request, Event::Progress(15)).await?);
    assert!(!report(&pool, request, Event::Stop(Some(16))).await?);
    assert!(slots::renew(&pool, &lease).await?);
    assert!(start(&pool, play).await?);
    for event in [
        Event::Start(None),
        Event::Progress(18),
        Event::Stop(Some(19)),
    ] {
        assert!(!report(&pool, request, event).await?, "{event:?}");
    }
    assert!(!start(&pool, next).await?);
    assert_eq!(
        progress::last(&pool, play.actor, play.item_id)
            .await?
            .unwrap()
            .position_ticks,
        12
    );
    assert!(report(&pool, play, Event::Stop(None)).await?);
    assert!(start(&pool, next).await?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn superseded_anonymous_stop_only_releases_its_own_stream(pool: PgPool) -> sqlx::Result<()> {
    let [play, device, next] = players(&pool, Some(2)).await?;
    let first = anonymous(play);
    let second = Playback {
        session_id: device.session_id,
        ..play
    };
    let lease = slots::admit(&pool, first).await?.unwrap();
    assert!(report(&pool, first, Event::Start(Some(10))).await?);
    assert!(report(&pool, second, Event::Start(Some(16))).await?);
    assert!(!start(&pool, next).await?);
    assert!(report(&pool, first, Event::Stop(Some(30))).await?);
    assert!(!slots::renew(&pool, &lease).await?);
    assert!(start(&pool, next).await?);
    assert_eq!(
        progress::last(&pool, play.actor, play.item_id)
            .await?
            .unwrap()
            .position_ticks,
        16
    );
    assert!(report(&pool, second, Event::Progress(17)).await?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn start_does_not_lock_the_login_while_waiting_for_a_password_change(
    pool: PgPool,
) -> sqlx::Result<()> {
    let [play, _, _] = players(&pool, Some(1)).await?;
    // Password assignment takes the user first and then revokes logins.
    let mut reset = pool.begin().await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM users WHERE id=$1 FOR UPDATE")
        .bind(play.actor)
        .fetch_one(&mut *reset)
        .await?;
    let db = pool.clone();
    let starting = tokio::spawn(async move { start(&db, play).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database()
                AND $1=ANY(pg_blocking_pids(pid)))",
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
    .expect("start should reach the account lock");
    sqlx::query("SELECT id FROM sessions WHERE id=$1 FOR UPDATE NOWAIT")
        .bind(play.session_id)
        .execute(&mut *reset)
        .await?;
    sqlx::query("UPDATE sessions SET revoked_at=now() WHERE id=$1")
        .bind(play.session_id)
        .execute(&mut *reset)
        .await?;
    reset.commit().await?;
    assert!(!starting.await.unwrap()?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn binding_the_first_start_preserves_the_live_get_failure_handle(
    pool: PgPool,
) -> sqlx::Result<()> {
    let [play, next, _] = players(&pool, Some(1)).await?;
    let request = Request {
        play_session_id: None,
        ..direct(play)
    };
    let lease = slots::admit(&pool, request).await?.unwrap();
    assert!(start(&pool, play).await?);
    slots::fail(&pool, &lease).await?;
    assert!(!slots::renew(&pool, &lease).await?);
    assert!(start(&pool, next).await?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn stop_before_the_first_report_is_repeatable_and_does_not_invent_history(
    pool: PgPool,
) -> sqlx::Result<()> {
    let [play, next, _] = players(&pool, Some(1)).await?;
    let lease = slots::admit(&pool, direct(play)).await?.unwrap();
    assert!(report(&pool, play, Event::Stop(Some(9))).await?);
    assert!(start(&pool, next).await?);
    assert!(report(&pool, play, Event::Stop(Some(11))).await?);
    assert!(!slots::renew(&pool, &lease).await?);
    assert!(
        progress::last(&pool, play.actor, play.item_id)
            .await?
            .is_none()
    );
    assert!(!start(&pool, play).await?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn another_account_can_play_the_same_cut_but_never_adopt_the_id(
    pool: PgPool,
) -> sqlx::Result<()> {
    let [first, next, _] = players(&pool, Some(1)).await?;
    let (actor, session_id) = sqlx::query_as(
        "WITH account AS (
            INSERT INTO users(username,role,enabled,max_streams)
            VALUES ('Other','admin',true,1) RETURNING id
         ), device AS (
            INSERT INTO devices(user_id,external_id,name)
            SELECT id,'Home','Home' FROM account RETURNING user_id,id
         )
         INSERT INTO sessions(user_id,device_id,token_digest,expires_at)
         SELECT user_id,id,$1,now()+interval '1 hour' FROM device RETURNING user_id,id",
    )
    .bind(gms_auth::token_digest("Other").as_slice())
    .fetch_one(&pool)
    .await?;
    let other = Playback {
        actor,
        session_id,
        ..first
    };
    assert!(start(&pool, first).await?);
    assert!(slots::admit(&pool, direct(other)).await?.is_none());
    let other = Playback {
        play_session_id: Uuid::new_v4(),
        ..other
    };
    assert!(start(&pool, other).await?);
    assert!(report(&pool, other, Event::Stop(None)).await?);
    assert!(!start(&pool, next).await?);
    sqlx::query("UPDATE sessions SET revoked_at=now() WHERE id=$1")
        .bind(first.session_id)
        .execute(&pool)
        .await?;
    assert!(start(&pool, next).await?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_one_concurrent_start_wins_even_with_three_logged_in_devices(
    pool: PgPool,
) -> sqlx::Result<()> {
    let [home, remote, idle] = players(&pool, Some(1)).await?;
    progress::reserve(&pool, idle.actor, idle.session_id, idle.item_id).await?;
    race(&pool, home, remote).await?;
    let count: i64 = sqlx::query_scalar("SELECT sum(play_count) FROM user_item_data")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 1);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn direct_ranges_before_and_after_start_share_one_slot(pool: PgPool) -> sqlx::Result<()> {
    let [mut play, other, _] = players(&pool, Some(1)).await?;
    play.play_session_id =
        progress::reserve(&pool, play.actor, play.session_id, play.item_id).await?;
    let request = Request {
        play_session_id: None,
        ..direct(play)
    };
    let early = slots::admit(&pool, request).await?.expect("first GET");
    let retry = slots::admit(&pool, request).await?.expect("range retry");
    slots::fail(&pool, &early).await?;
    assert!(slots::renew(&pool, &retry).await?);
    assert!(!start(&pool, other).await?);
    assert!(start(&pool, play).await?);
    assert!(report(&pool, play, Event::Progress(42)).await?);
    assert!(report(&pool, play, Event::Progress(17)).await?);
    assert!(start(&pool, play).await?);
    for next in [request, direct(play)] {
        assert!(slots::admit(&pool, next).await?.is_some());
        assert!(slots::renew(&pool, &retry).await?);
    }
    assert_eq!(
        progress::last(&pool, play.actor, play.item_id)
            .await?
            .unwrap()
            .position_ticks,
        17
    );
    assert!(!start(&pool, other).await?);
    assert!(slots::admit(&pool, direct(other)).await?.is_none());
    assert!(report(&pool, play, Event::Stop(None)).await?);
    assert!(!slots::renew(&pool, &retry).await?);
    assert!(start(&pool, other).await?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn repeated_stop_and_late_id_never_release_the_next_start(pool: PgPool) -> sqlx::Result<()> {
    let [play, a, b] = players(&pool, Some(1)).await?;
    assert!(start(&pool, play).await?);
    assert!(report(&pool, play, Event::Stop(Some(9))).await?);
    assert!(slots::admit(&pool, direct(play)).await?.is_none());
    let winner = race(&pool, a, b).await?;
    assert!(report(&pool, play, Event::Stop(Some(30))).await?);
    assert_eq!(
        progress::last(&pool, play.actor, play.item_id)
            .await?
            .unwrap()
            .position_ticks,
        9
    );
    let loser = if winner.session_id == a.session_id {
        b
    } else {
        a
    };
    assert!(!start(&pool, loser).await?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn failed_admission_cannot_be_reopened_or_free_a_successor(pool: PgPool) -> sqlx::Result<()> {
    let [play, a, b] = players(&pool, Some(1)).await?;
    let lease = slots::admit(&pool, direct(play)).await?.expect("start");
    assert!(!start(&pool, b).await?);
    slots::fail(&pool, &lease).await?;
    assert!(!slots::renew(&pool, &lease).await?);
    assert!(slots::admit(&pool, direct(play)).await?.is_none());
    assert!(!start(&pool, play).await?);
    let winner = race(&pool, a, b).await?;
    slots::fail(&pool, &lease).await?;
    let loser = if winner.session_id == a.session_id {
        b
    } else {
        a
    };
    assert!(!start(&pool, loser).await?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn expiry_and_renewal_use_the_database_clock_without_resurrecting_old_ids(
    pool: PgPool,
) -> sqlx::Result<()> {
    let [play, a, b] = players(&pool, Some(1)).await?;
    let lease = slots::admit(&pool, direct(play)).await?.expect("admission");
    assert!(start(&pool, play).await?);
    assert!(report(&pool, play, Event::Progress(25)).await?);
    let age = async |offset: i32| {
        sqlx::query("UPDATE playback_slots SET expires_at=clock_timestamp()+make_interval(secs=>$1) WHERE play_session_id=$2")
            .bind(f64::from(offset)).bind(play.play_session_id).execute(&pool).await.unwrap();
    };
    age(5).await;
    assert!(progress::ping(&pool, play.actor, play.session_id, play.play_session_id).await?);
    let remaining: bool = sqlx::query_scalar(
        "SELECT expires_at-clock_timestamp() BETWEEN interval '85 seconds' AND interval '90 seconds'
         FROM playback_slots WHERE play_session_id=$1",
    ).bind(play.play_session_id).fetch_one(&pool).await?;
    assert!(remaining);
    age(-1).await;
    assert!(!slots::renew(&pool, &lease).await?);
    assert!(!progress::ping(&pool, play.actor, play.session_id, play.play_session_id).await?);
    assert!(!start(&pool, play).await?);
    assert!(!report(&pool, play, Event::Progress(30)).await?);
    assert!(slots::admit(&pool, direct(play)).await?.is_none());
    race(&pool, a, b).await?;
    assert_eq!(
        progress::last(&pool, play.actor, play.item_id)
            .await?
            .unwrap()
            .position_ticks,
        25
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn superseding_a_position_does_not_evict_a_stream(pool: PgPool) -> sqlx::Result<()> {
    let [first, device, next] = players(&pool, Some(2)).await?;
    let second = Playback {
        session_id: device.session_id,
        play_session_id: device.play_session_id,
        ..first
    };
    assert!(report(&pool, first, Event::Start(Some(10))).await?);
    assert!(report(&pool, second, Event::Start(Some(16))).await?);
    assert!(!start(&pool, next).await?);
    assert!(report(&pool, first, Event::Stop(Some(30))).await?);
    assert!(start(&pool, next).await?);
    assert_eq!(
        progress::last(&pool, first.actor, first.item_id)
            .await?
            .unwrap()
            .position_ticks,
        16
    );
    assert!(
        progress::ping(
            &pool,
            second.actor,
            second.session_id,
            second.play_session_id
        )
        .await?
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn unlimited_accounts_still_bind_each_request_to_a_live_login_and_source(
    pool: PgPool,
) -> sqlx::Result<()> {
    let [a, b, c] = players(&pool, None).await?;
    for play in [a, b, c] {
        assert!(start(&pool, play).await?);
    }
    let request = direct(a);
    for denied in [
        Request {
            session_id: b.session_id,
            ..request
        },
        Request {
            actor: Uuid::new_v4(),
            ..request
        },
        Request {
            file_id: b.file_id,
            ..request
        },
        Request {
            item_id: b.item_id,
            ..request
        },
        Request {
            play_session_id: Some(Uuid::nil()),
            ..request
        },
    ] {
        assert!(slots::admit(&pool, denied).await?.is_none());
    }
    let lease = slots::admit(&pool, request).await?.expect("valid lease");
    sqlx::query("UPDATE sessions SET revoked_at=now() WHERE id=$1")
        .bind(a.session_id)
        .execute(&pool)
        .await?;
    assert!(!slots::renew(&pool, &lease).await?);
    assert!(slots::admit(&pool, request).await?.is_none());
    let lease = slots::admit(&pool, direct(b)).await?.unwrap();
    sqlx::query("DELETE FROM library_grants")
        .execute(&pool)
        .await?;
    assert!(!slots::renew(&pool, &lease).await?);
    assert!(slots::admit(&pool, direct(b)).await?.is_none());
    Ok(())
}
