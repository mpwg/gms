// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{AccountError, create_user, setup_admin},
    devices::{list, options, remove, set_name},
    sessions::{
        Client, Device, Login, Session, SessionError, authenticate, authenticate_admin, resolve,
        resolve_admin,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

const PASSWORD: &str = "example password";

async fn login(pool: &PgPool, username: &str, id: &str) -> Login {
    authenticate(
        pool,
        username,
        PASSWORD.into(),
        Device { id, name: "Player" },
    )
    .await
    .unwrap()
}

async fn admin(pool: &PgPool) -> Session {
    setup_admin(pool, "Owner", PASSWORD.into()).await.unwrap();
    login(pool, "Owner", "phone").await.session
}

async fn playback(pool: &PgPool, session: &Session) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "WITH library AS (
            INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id
         ), movie AS (
            INSERT INTO items(library_id,kind,name) SELECT id,'movie','Film' FROM library RETURNING id
         )
         INSERT INTO playback_sessions(user_id,session_id,item_id,last_seen_at)
         SELECT $1,$2,id,'2024-01-05 03:04:05.123456+01' FROM movie RETURNING id",
    )
    .bind(session.user_id)
    .bind(session.id)
    .fetch_one(pool)
    .await
}

// Jellyfin 12.4.0, GET /Devices with EnableAllDevices and a regular user's ID.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn activity_selects_the_latest_login_or_playback_per_external_id(
    pool: PgPool,
) -> sqlx::Result<()> {
    let actor = admin(&pool).await;
    let user = create_user(&pool, actor.user_id, "Viewer", PASSWORD.into())
        .await
        .unwrap();
    login(&pool, "Owner", "tablet").await;
    let shared = login(&pool, "Owner", "tv").await;
    let viewer = authenticate(
        &pool,
        "Viewer",
        PASSWORD.into(),
        Client {
            device: Device {
                id: "tv",
                name: "Screen",
            },
            app_name: "Cinema",
            app_version: "1.2",
        },
    )
    .await
    .unwrap();
    sqlx::query(
        "UPDATE sessions SET created_at=CASE id
            WHEN $1 THEN timestamptz '2024-01-03 00:00:00Z'
            WHEN $2 THEN timestamptz '2024-01-02 00:00:00Z'
            ELSE timestamptz '2024-01-04 00:00:00Z' END",
    )
    .bind(shared.session.id)
    .bind(viewer.session.id)
    .execute(&pool)
    .await?;
    playback(&pool, &viewer.session).await?;

    let devices = list(&pool, &actor, Some(user), None).await.unwrap();
    assert_eq!(
        devices
            .iter()
            .map(|d| d.external_id.as_str())
            .collect::<Vec<_>>(),
        ["tv", "phone", "tablet"]
    );
    let latest = &devices[0];
    assert_eq!(latest.name, "Screen");
    assert_eq!(latest.user_id, user);
    assert_eq!(latest.username, "Viewer");
    assert_eq!(latest.app_name, "Cinema");
    assert_eq!(latest.app_version, "1.2");
    assert_eq!(latest.last_activity, "2024-01-05T02:04:05.123456Z");
    assert_eq!(devices[1].last_activity, "2024-01-04T00:00:00.000000Z");
    assert!(matches!(
        list(&pool, &actor, Some(Uuid::nil()), None).await,
        Err(AccountError::NotFound)
    ));
    Ok(())
}

// Jellyfin 12.4.0, GET and POST /Devices/Options with a synthetic ID.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn options_can_precede_login_and_keep_their_id_when_cleared(pool: PgPool) {
    let actor = admin(&pool).await;
    assert!(matches!(
        options(&pool, &actor, "tv").await,
        Err(AccountError::NotFound)
    ));
    set_name(&pool, &actor, "tv", Some("Den")).await.unwrap();
    let saved = options(&pool, &actor, "tv").await.unwrap();
    assert_eq!(saved.external_id, "tv");
    assert_eq!(saved.custom_name.as_deref(), Some("Den"));
    assert!(
        list(&pool, &actor, None, Some("tv"))
            .await
            .unwrap()
            .is_empty()
    );

    login(&pool, "Owner", "tv").await;
    let devices = list(&pool, &actor, None, Some("tv")).await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, "Player");
    assert_eq!(devices[0].custom_name.as_deref(), Some("Den"));
    set_name(&pool, &actor, "tv", Some("   ")).await.unwrap();
    let cleared = options(&pool, &actor, "tv").await.unwrap();
    assert_eq!(cleared.id, saved.id);
    assert_eq!(cleared.custom_name, None);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_options_do_not_replace_the_saved_name(pool: PgPool) {
    let actor = admin(&pool).await;
    let limit = "é".repeat(256);
    set_name(&pool, &actor, "tv", Some(&limit)).await.unwrap();
    for bad in ["Bad\nname", "Bad\0name", &"é".repeat(257)] {
        assert!(matches!(
            set_name(&pool, &actor, "tv", Some(bad)).await,
            Err(AccountError::Invalid)
        ));
    }
    assert_eq!(
        options(&pool, &actor, "tv").await.unwrap().custom_name,
        Some(limit)
    );
    for id in [" ", "bad\0id"] {
        assert!(matches!(
            set_name(&pool, &actor, id, None).await,
            Err(AccountError::Invalid)
        ));
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ambiguous_device_removal_preserves_both_accounts(pool: PgPool) {
    let actor = admin(&pool).await;
    create_user(&pool, actor.user_id, "Viewer", PASSWORD.into())
        .await
        .unwrap();
    let first = login(&pool, "Owner", "tv").await;
    let second = login(&pool, "Viewer", "tv").await;
    assert!(matches!(
        remove(&pool, &actor, "tv").await,
        Err(AccountError::Invalid)
    ));
    for kept in [first, second] {
        resolve(&pool, &kept.token, None).await.unwrap();
    }
}

// Jellyfin 12.4.0 revokes the API login on DELETE /Devices. GMS must also
// retain its independent browser channel and the player's saved history.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn removal_revokes_api_sessions_only_and_preserves_history_and_options(
    pool: PgPool,
) -> sqlx::Result<()> {
    let actor = admin(&pool).await;
    let browser = authenticate_admin(&pool, "Owner", PASSWORD.into(), Uuid::nil())
        .await
        .unwrap();
    let id = &browser.session.external_id;
    create_user(&pool, actor.user_id, "Viewer", PASSWORD.into())
        .await
        .unwrap();
    let viewer = login(&pool, "Viewer", id).await;
    let history = playback(&pool, &viewer.session).await?;
    set_name(&pool, &actor, id, Some("Den")).await.unwrap();

    remove(&pool, &actor, id).await.unwrap();
    assert!(matches!(
        resolve(&pool, &viewer.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    resolve_admin(&pool, &browser.token).await.unwrap();
    assert_eq!(list(&pool, &actor, None, None).await.unwrap().len(), 1);
    assert!(matches!(
        remove(&pool, &actor, id).await,
        Err(AccountError::NotFound)
    ));
    assert_eq!(
        options(&pool, &actor, id)
            .await
            .unwrap()
            .custom_name
            .as_deref(),
        Some("Den")
    );
    let retained: Uuid = sqlx::query_scalar("SELECT session_id FROM playback_sessions WHERE id=$1")
        .bind(history)
        .fetch_one(&pool)
        .await?;
    assert_eq!(retained, viewer.session.id);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn all_operations_require_a_current_admin_api_session(pool: PgPool) -> sqlx::Result<()> {
    let actor = admin(&pool).await;
    let browser = authenticate_admin(&pool, "Owner", PASSWORD.into(), Uuid::new_v4())
        .await
        .unwrap();
    for (actor, change) in [
        (&browser.session, ""),
        (&actor, "UPDATE users SET role='user'"),
        (&actor, "UPDATE users SET role='admin', enabled=false"),
        (
            &actor,
            "UPDATE users SET enabled=true; UPDATE sessions SET revoked_at=now()",
        ),
        (
            &actor,
            "UPDATE sessions SET revoked_at=NULL, created_at=now()-interval '1 day', expires_at=now()",
        ),
    ] {
        if !change.is_empty() {
            sqlx::raw_sql(change).execute(&pool).await?;
        }
        assert!(
            matches!(
                list(&pool, actor, None, None).await,
                Err(AccountError::Forbidden)
            ),
            "{change}"
        );
        assert!(
            matches!(
                options(&pool, actor, "phone").await,
                Err(AccountError::Forbidden)
            ),
            "{change}"
        );
        assert!(
            matches!(
                set_name(&pool, actor, "phone", None).await,
                Err(AccountError::Forbidden)
            ),
            "{change}"
        );
        for id in ["phone", "bad\0id"] {
            assert!(
                matches!(remove(&pool, actor, id).await, Err(AccountError::Forbidden)),
                "{change}, id={id:?}"
            );
        }
    }
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_splits_legacy_shared_devices_without_reissuing_session_ids(
    pool: PgPool,
) -> sqlx::Result<()> {
    let migrations = sqlx::migrate!();
    migrations.run_to(51, &pool).await.unwrap();
    let user = setup_admin(&pool, "Owner", PASSWORD.into()).await.unwrap();
    let browser = Uuid::new_v4();
    let external = format!("gms-admin-{browser}");
    let player = Uuid::new_v4();
    let cookie = Uuid::new_v4();
    sqlx::query(
        "WITH legacy AS (
            INSERT INTO devices(user_id,external_id,name) VALUES($1,$2,'Screen') RETURNING id
         )
         INSERT INTO sessions(id,user_id,device_id,admin_browser,token_digest,expires_at)
         SELECT s.id,$1,d.id,s.browser,sha256(uuid_send(s.id)),now()+interval '1 hour'
         FROM legacy d CROSS JOIN (VALUES ($3::uuid,false),($4::uuid,true)) s(id,browser)",
    )
    .bind(user)
    .bind(&external)
    .bind(player)
    .bind(cookie)
    .execute(&pool)
    .await?;
    migrations.run(&pool).await.unwrap();
    let rows: Vec<(Uuid, Uuid, String, bool)> = sqlx::query_as(
        "SELECT s.id,d.id,d.name,s.revoked_at IS NULL
         FROM sessions s JOIN devices d ON d.id=s.device_id
         WHERE d.external_id=$1 AND s.user_id=$2 ORDER BY s.admin_browser",
    )
    .bind(&external)
    .bind(user)
    .fetch_all(&pool)
    .await?;
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].1, rows[1].1);
    assert_eq!(rows[0], (player, rows[0].1, "Screen".into(), true));
    assert_eq!(
        rows[1],
        (cookie, rows[1].1, "GMS Administration".into(), true)
    );
    let replacement = authenticate_admin(&pool, "Owner", PASSWORD.into(), browser)
        .await
        .unwrap();
    assert_eq!(replacement.session.device_id, rows[1].1);
    let surviving: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM sessions WHERE revoked_at IS NULL ORDER BY admin_browser",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(surviving, [player, replacement.session.id]);
    Ok(())
}
