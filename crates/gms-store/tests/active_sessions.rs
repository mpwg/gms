// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{Role, create_user, set_grant, set_role, setup_admin},
    active_sessions::{list, report, report_to, view},
    catalog,
    devices::set_name,
    session_members,
    sessions::{Client, Device, Session, SessionError, authenticate, authenticate_admin, logout},
};
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use std::time::Duration;
use uuid::Uuid;

const PASSWORD: &str = "example password";

async fn login(pool: &PgPool, username: &str, id: &str) -> Session {
    authenticate(
        pool,
        username,
        PASSWORD.into(),
        Client {
            device: Device { id, name: "Player" },
            app_name: "Cinema",
            app_version: "1.2",
        },
    )
    .await
    .unwrap()
    .session
}

async fn admin(pool: &PgPool) -> Session {
    setup_admin(pool, "Owner", PASSWORD.into()).await.unwrap();
    login(pool, "Owner", "tv").await
}

async fn movie(pool: &PgPool) -> sqlx::Result<(Uuid, Uuid)> {
    let mut db = pool.acquire().await?;
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    let root = catalog::register_root(&mut db, library, "/movies").await?;
    let item = catalog::create_item(&mut db, library, catalog::Item::Movie, "Film").await?;
    let edition = catalog::edition(&mut db, item, "Original").await?;
    let file = Uuid::from_u128(42);
    catalog::save_file(&mut db, library, root, file, "film.mkv").await?;
    catalog::link_file(&mut db, edition, file).await?;
    Ok((library, item))
}

// Jellyfin 12.4.0, GET /Sessions and POST /Sessions/Capabilities/Full.
// Each API login has its own capabilities, including on a shared device.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn capabilities_follow_one_login_and_visibility_follows_the_current_role(pool: PgPool) {
    let owner = admin(&pool).await;
    authenticate_admin(&pool, "Owner", PASSWORD.into(), Uuid::nil())
        .await
        .unwrap();
    create_user(&pool, owner.user_id, "Viewer", PASSWORD.into())
        .await
        .unwrap();
    let tv = login(&pool, "Viewer", "tv").await;
    let phone = login(&pool, "Viewer", "phone").await;
    let payload = json!({"PlayableMediaTypes":["Video"],"SupportsMediaControl":true});
    report(&pool, &tv, &payload).await.unwrap();

    let all = list(&pool, &owner, None, 0).await.unwrap();
    assert_eq!(all.len(), 3);
    let shared = list(&pool, &owner, Some("tv"), 0).await.unwrap();
    assert_eq!(shared.len(), 2);
    assert_eq!(
        shared
            .iter()
            .find(|s| s.id == owner.id)
            .unwrap()
            .capabilities,
        None
    );

    let own = list(&pool, &tv, None, 0).await.unwrap();
    assert_eq!(own.len(), 2);
    let player = own.iter().find(|s| s.id == tv.id).unwrap();
    assert_eq!(player.capabilities.as_ref(), Some(&payload));
    assert_eq!(player.username, "Viewer");
    assert_eq!(player.user_id, tv.user_id);
    assert_eq!(player.app_name, "Cinema");
    assert_eq!(player.app_version, "1.2");
    assert_eq!(player.external_id, "tv");
    assert_eq!(
        own.iter().find(|s| s.id == phone.id).unwrap().capabilities,
        None
    );
    set_role(&pool, owner.user_id, tv.user_id, Role::Admin)
        .await
        .unwrap();
    assert_eq!(list(&pool, &tv, None, 0).await.unwrap().len(), 3);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_reports_preserve_the_last_complete_document(pool: PgPool) {
    let tv = admin(&pool).await;
    // PostgreSQL prints {"x": ""} with nine bytes of JSON syntax.
    let limit = json!({"x": "a".repeat(65_527)});
    report(&pool, &tv, &limit).await.unwrap();
    for bad in [
        json!([]),
        json!({"x": "é".repeat(32_764)}),
        json!({"Name": ["bad\0name"]}),
        json!({"bad\0key": true}),
    ] {
        assert!(matches!(
            report(&pool, &tv, &bad).await,
            Err(SessionError::InvalidDevice)
        ));
    }
    let visible = list(&pool, &tv, None, 0).await.unwrap();
    assert_eq!(visible[0].capabilities.as_ref(), Some(&limit));
    let replacement = json!({"SupportsMediaControl": false});
    report(&pool, &tv, &replacement).await.unwrap();
    let visible = list(&pool, &tv, None, 0).await.unwrap();
    assert_eq!(visible[0].capabilities, Some(replacement));
}

async fn rejected(pool: &PgPool, actor: &Session) {
    assert!(matches!(
        list(pool, actor, Some("absent"), 0).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(matches!(
        report(pool, actor, &json!({})).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(matches!(
        view(pool, actor, actor.id, Uuid::nil()).await,
        Err(SessionError::Unauthorized)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn capabilities_do_not_survive_replacement_or_logout(pool: PgPool) {
    let old = admin(&pool).await;
    report(&pool, &old, &json!({"PlayableMediaTypes":["Video"]}))
        .await
        .unwrap();
    let observer = login(&pool, "Owner", "phone").await;
    let current = authenticate(
        &pool,
        "Owner",
        PASSWORD.into(),
        Device {
            id: "tv",
            name: "Screen",
        },
    )
    .await
    .unwrap();
    rejected(&pool, &old).await;
    let visible = list(&pool, &observer, Some("tv"), 0).await.unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, current.session.id);
    assert_eq!(visible[0].capabilities, None);
    logout(&pool, &current.token, None).await.unwrap();
    rejected(&pool, &current.session).await;
    assert!(
        list(&pool, &observer, Some("tv"), 0)
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn browser_forged_expired_and_disabled_logins_cannot_read_or_report(
    pool: PgPool,
) -> sqlx::Result<()> {
    let owner = admin(&pool).await;
    let browser = authenticate_admin(&pool, "Owner", PASSWORD.into(), Uuid::nil())
        .await
        .unwrap();
    rejected(&pool, &browser.session).await;
    create_user(&pool, owner.user_id, "Viewer", PASSWORD.into())
        .await
        .unwrap();
    let mut viewer = login(&pool, "Viewer", "tv").await;
    let device = viewer.device_id;
    viewer.device_id = owner.device_id;
    rejected(&pool, &viewer).await;
    viewer.device_id = device;
    let user = viewer.user_id;
    viewer.user_id = owner.user_id;
    rejected(&pool, &viewer).await;
    viewer.user_id = user;
    for change in [
        "UPDATE users SET enabled=false WHERE username='Viewer'",
        "UPDATE users SET enabled=true WHERE username='Viewer';
         UPDATE sessions SET created_at=now()-interval '1 day', expires_at=now()
         WHERE user_id=(SELECT id FROM users WHERE username='Viewer')",
    ] {
        sqlx::raw_sql(change).execute(&pool).await?;
        rejected(&pool, &viewer).await;
        assert_eq!(list(&pool, &owner, None, 0).await.unwrap().len(), 1);
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn activity_tracks_login_playback_and_new_reports_per_device(
    pool: PgPool,
) -> sqlx::Result<()> {
    let tv = admin(&pool).await;
    let phone = login(&pool, "Owner", "phone").await;
    set_name(&pool, &tv, "tv", Some("Den")).await.unwrap();
    sqlx::query("UPDATE sessions SET created_at='2024-01-01 01:00:00+01'")
        .execute(&pool)
        .await?;
    sqlx::query(
        "WITH library AS (
            INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id
         ), movie AS (
            INSERT INTO items(library_id,kind,name) SELECT id,'movie','Film' FROM library RETURNING id
         )
         INSERT INTO playback_sessions(user_id,session_id,item_id,last_seen_at)
         SELECT $1,$2,id,t FROM movie CROSS JOIN (VALUES
            (timestamptz '2024-01-03 04:00:00.123456+01'),
            (timestamptz '2024-01-02 04:00:00+01')
         ) AS plays(t)",
    )
    .bind(tv.user_id)
    .bind(tv.id)
    .execute(&pool)
    .await?;

    let history = list(&pool, &tv, None, -1).await.unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].id, tv.id);
    assert_eq!(history[0].device_name, "Player");
    assert_eq!(history[0].custom_name.as_deref(), Some("Den"));
    assert_eq!(
        history[0].last_playback.as_deref(),
        Some("2024-01-03T03:00:00.123456Z")
    );
    assert_eq!(history[0].last_activity, "2024-01-03T03:00:00.123456Z");
    assert_eq!(history[1].last_playback, None);
    assert_eq!(history[1].last_activity, "2024-01-01T00:00:00.000000Z");
    // Jellyfin 12.4.0 GET /Sessions matches a device ID in another case.
    assert_eq!(list(&pool, &tv, Some("TV"), 0).await.unwrap().len(), 1);
    assert!(list(&pool, &tv, None, 300).await.unwrap().is_empty());
    report(&pool, &phone, &json!({})).await.unwrap();
    let recent = list(&pool, &tv, None, 300).await.unwrap();
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].id, phone.id);
    assert_eq!(recent[0].last_playback, None);
    Ok(())
}

// Jellyfin 12.4.0 POST /Sessions/Capabilities?id=... updates the other
// login of the same account. GMS isolates accounts even for administrators.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn targeted_reports_only_reach_an_active_api_login_of_the_same_user(
    pool: PgPool,
) -> sqlx::Result<()> {
    let tv = admin(&pool).await;
    let phone = login(&pool, "Owner", "phone").await;
    let payload = json!({"SupportedCommands":["Play"]});
    let (_, item) = movie(&pool).await?;
    assert!(report_to(&pool, &phone, tv.id, &payload).await.unwrap());
    assert!(view(&pool, &phone, tv.id, item).await.unwrap());
    assert!(matches!(
        view(&pool, &phone, tv.id, Uuid::nil()).await,
        Err(SessionError::InvalidDevice)
    ));
    let target = list(&pool, &phone, Some("tv"), 0).await.unwrap();
    assert_eq!(target[0].capabilities.as_ref(), Some(&payload));
    assert_eq!(target[0].viewing.as_ref().unwrap().item_id, item);
    let caller = list(&pool, &phone, Some("phone"), 0).await.unwrap();
    assert_eq!(caller[0].capabilities, None);
    assert!(caller[0].viewing.is_none());

    create_user(&pool, tv.user_id, "Viewer", PASSWORD.into())
        .await
        .unwrap();
    let other = login(&pool, "Viewer", "tv").await;
    let browser = authenticate_admin(&pool, "Owner", PASSWORD.into(), Uuid::nil())
        .await
        .unwrap();
    let replacement = login(&pool, "Owner", "tv").await;
    sqlx::query(
        "UPDATE sessions SET created_at=now()-interval '1 day', expires_at=now() WHERE id=$1",
    )
    .bind(replacement.id)
    .execute(&pool)
    .await?;
    for id in [
        Uuid::nil(),
        other.id,
        browser.session.id,
        tv.id,
        replacement.id,
    ] {
        assert!(
            !report_to(&pool, &phone, id, &payload).await.unwrap(),
            "{id}"
        );
        assert!(!view(&pool, &phone, id, item).await.unwrap(), "{id}");
    }
    assert!(matches!(
        report_to(&pool, &tv, phone.id, &payload).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(matches!(
        view(&pool, &tv, phone.id, item).await,
        Err(SessionError::Unauthorized)
    ));
    assert_eq!(
        list(&pool, &phone, Some("phone"), 0).await.unwrap()[0].capabilities,
        None
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn neither_admin_nor_additional_viewer_can_report_for_another_account(
    pool: PgPool,
) -> sqlx::Result<()> {
    let owner = admin(&pool).await;
    let (library, item) = movie(&pool).await?;
    for name in ["Host", "Guest"] {
        let user = create_user(&pool, owner.user_id, name, PASSWORD.into())
            .await
            .unwrap();
        set_grant(&pool, owner.user_id, user, library, true)
            .await
            .unwrap();
    }
    let host = login(&pool, "Host", "screen").await;
    let guest = login(&pool, "Guest", "screen").await;
    session_members::change(&pool, &owner, host.id, guest.user_id, true)
        .await
        .unwrap();
    let payload = json!({"SupportsMediaControl":true});
    for actor in [&owner, &guest] {
        assert!(view(&pool, actor, actor.id, item).await.unwrap());
        assert!(!view(&pool, actor, host.id, item).await.unwrap());
        assert!(!report_to(&pool, actor, host.id, &payload).await.unwrap());
    }
    let visible = list(&pool, &host, None, 0).await.unwrap();
    assert_eq!(visible.len(), 1);
    assert!(visible[0].viewing.is_none());
    assert!(visible[0].capabilities.is_none());
    Ok(())
}

async fn wait_for_report(blocker: &mut PgConnection) {
    let wait = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_locks
             WHERE NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",
        )
        .fetch_one(&mut *blocker)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .expect("report never waited for the other login");
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn target_logout_in_progress_prevents_a_late_report(pool: PgPool) -> sqlx::Result<()> {
    let tv = admin(&pool).await;
    let phone = login(&pool, "Owner", "phone").await;
    let mut logout = pool.begin().await?;
    sqlx::query("UPDATE sessions SET revoked_at=now() WHERE id=$1")
        .bind(tv.id)
        .execute(&mut *logout)
        .await?;
    let payload = json!({"SupportsMediaControl":true});
    let mut attempt = std::pin::pin!(report_to(&pool, &phone, tv.id, &payload));
    tokio::select! {
        _ = &mut attempt => panic!("report completed before logout"),
        () = wait_for_report(&mut logout) => (),
    }
    logout.commit().await?;
    assert!(!attempt.await.unwrap());
    Ok(())
}

async fn ordered_logins(pool: &PgPool) -> [Session; 2] {
    let mut logins = [admin(pool).await, login(pool, "Owner", "phone").await];
    logins.sort_by_key(|s| s.id);
    logins
}

// Hold the second login until the first expires. Both must still be active
// after the wait, regardless of which one is sending the report.
async fn expire_first(
    pool: &PgPool,
    first: Uuid,
    second: Uuid,
    attempt: impl Future<Output = Result<bool, SessionError>>,
) -> Result<bool, SessionError> {
    let mut blocker = pool.begin().await?;
    sqlx::query("SELECT FROM sessions WHERE id=$1 FOR UPDATE")
        .bind(second)
        .execute(&mut *blocker)
        .await?;
    sqlx::query(
        "UPDATE sessions SET expires_at=clock_timestamp()+interval '2 seconds' WHERE id=$1",
    )
    .bind(first)
    .execute(pool)
    .await?;
    let mut attempt = std::pin::pin!(attempt);
    tokio::select! {
        result = &mut attempt => panic!("report did not wait for both logins: {result:?}"),
        () = wait_for_report(&mut blocker) => (),
    }
    sqlx::query(
        "SELECT pg_sleep_until(expires_at) FROM sessions
         WHERE id=$1 AND expires_at>clock_timestamp()",
    )
    .bind(first)
    .fetch_one(&mut *blocker)
    .await
    .expect("first login must still be active when the report starts waiting");
    blocker.commit().await?;
    attempt.await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn sender_expiry_while_waiting_prevents_capability_updates(pool: PgPool) -> sqlx::Result<()> {
    let [sender, target] = ordered_logins(&pool).await;
    let payload = json!({"SupportsMediaControl":true});
    let attempt = report_to(&pool, &sender, target.id, &payload);
    let result = expire_first(&pool, sender.id, target.id, attempt).await;
    assert!(
        matches!(result, Err(SessionError::Unauthorized)),
        "{result:?}"
    );
    assert!(
        list(&pool, &target, None, 0).await.unwrap()[0]
            .capabilities
            .is_none()
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn sender_expiry_while_waiting_prevents_viewing_updates(pool: PgPool) -> sqlx::Result<()> {
    let [sender, target] = ordered_logins(&pool).await;
    let (_, item) = movie(&pool).await?;
    let attempt = view(&pool, &sender, target.id, item);
    let result = expire_first(&pool, sender.id, target.id, attempt).await;
    assert!(
        matches!(result, Err(SessionError::Unauthorized)),
        "{result:?}"
    );
    assert!(
        list(&pool, &target, None, 0).await.unwrap()[0]
            .viewing
            .is_none()
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn target_expiry_while_waiting_prevents_viewing_updates(pool: PgPool) -> sqlx::Result<()> {
    let [target, sender] = ordered_logins(&pool).await;
    let (_, item) = movie(&pool).await?;
    let attempt = view(&pool, &sender, target.id, item);
    assert!(
        !expire_first(&pool, target.id, sender.id, attempt)
            .await
            .unwrap()
    );
    let updated: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM session_viewing WHERE session_id=$1)")
            .bind(target.id)
            .fetch_one(&pool)
            .await?;
    assert!(!updated);
    Ok(())
}
