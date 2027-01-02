// SPDX-License-Identifier: AGPL-3.0-or-later

//! #46. OpenID Connect Core 1.0 §5.7 and Jellyfin OpenAPI 12.4.0
//! QuickConnectResult. GMS accepts the linked issuer and subject as
//! approval. Only the requesting client receives a session at exchange.

mod legacy_login;

use gms_store::{
    accounts::{self, Role},
    oidc::{self, Identity, authorize_device},
    quick_connect::{Client, QuickError, authorize, exchange, initiate, state},
    sessions::{self, Device, Login},
};
use sqlx::PgPool;
use uuid::Uuid;

const ID: Identity<'static> = Identity {
    issuer: "https://id.example.test/A",
    subject: "X",
};
const TV: Client<'static> = Client {
    app_name: "Player",
    app_version: "1.0",
    device: Device {
        id: "tv",
        name: "Screen",
    },
};

async fn setup(pool: &PgPool) -> (Uuid, Uuid) {
    let owner = accounts::setup_admin(pool, "Alex", "fixture".into())
        .await
        .unwrap();
    let user = accounts::create_user(pool, owner, "Sam", "fixture".into())
        .await
        .unwrap();
    oidc::link(pool, ID, "Sam", "fixture".into()).await.unwrap();
    (owner, user)
}

async fn login(pool: &PgPool, name: &str) -> Login {
    sessions::authenticate(
        pool,
        name,
        "fixture".into(),
        Device {
            id: "phone",
            name: "Phone",
        },
    )
    .await
    .unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_the_requesting_device_gets_one_session_with_current_permissions(pool: PgPool) {
    let (owner, user) = setup(&pool).await;
    accounts::set_role(&pool, owner, user, Role::Admin)
        .await
        .unwrap();
    let challenge = initiate(&pool, TV).await.unwrap();
    let expiry: String = sqlx::query_scalar("SELECT expires_at::text FROM quick_connect")
        .fetch_one(&pool)
        .await
        .unwrap();
    for unknown in [
        Identity {
            issuer: "https://id.example.test/B",
            ..ID
        },
        Identity { subject: "Y", ..ID },
        Identity {
            subject: "X\0",
            ..ID
        },
    ] {
        assert!(matches!(
            authorize_device(&pool, unknown, &challenge.code).await,
            Err(QuickError::Forbidden)
        ));
    }
    assert!(!state(&pool, &challenge.secret).await.unwrap().authenticated);
    authorize_device(&pool, ID, &challenge.code).await.unwrap();
    let ready = state(&pool, &challenge.secret).await.unwrap();
    assert!(ready.authenticated);
    assert!(ready.date_added > challenge.date_added);
    let records: (i64, i64, String) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM devices), (SELECT count(*) FROM sessions),
                expires_at::text FROM quick_connect",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(records, (0, 0, expiry));
    assert!(matches!(
        exchange(
            &pool,
            &challenge.secret,
            Client {
                app_version: "2.0",
                ..TV
            }
        )
        .await,
        Err(QuickError::NotFound)
    ));

    accounts::set_role(&pool, owner, user, Role::User)
        .await
        .unwrap();
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    accounts::set_grant(&pool, owner, user, library, true)
        .await
        .unwrap();
    let login = match tokio::join!(
        exchange(&pool, &challenge.secret, TV),
        exchange(&pool, &challenge.secret, TV)
    ) {
        (Ok(login), Err(QuickError::NotFound)) | (Err(QuickError::NotFound), Ok(login)) => login,
        _ => panic!("expected exactly one exchange"),
    };
    let session = sessions::resolve(&pool, &login.token, Some("tv"))
        .await
        .unwrap();
    assert_eq!(session.user_id, user);
    assert_eq!(session.role, Role::User);
    assert_eq!(
        sessions::profile(&pool, &session).await.unwrap().libraries,
        [library]
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_preserves_pending_and_approved_requests_and_existing_links(pool: PgPool) {
    let migrations = sqlx::migrate!();
    migrations.run_to(44, &pool).await.unwrap();
    let (owner, user) = setup(&pool).await;
    let admin = legacy_login::insert(&pool, owner, "phone", "Phone").await;
    let approved = "a".repeat(64);
    let pending = "b".repeat(64);
    sqlx::query(
        "INSERT INTO quick_connect(secret_digest, code, device_id, device_name,
                                   app_name, app_version, approved_session_id)
         VALUES ($1,'123456','tv','Screen','Player','1.0',$3),
                ($2,'654321','tv','Screen','Player','1.0',NULL)",
    )
    .bind(gms_auth::token_digest(&approved).as_slice())
    .bind(gms_auth::token_digest(&pending).as_slice())
    .bind(admin.id)
    .execute(&pool)
    .await
    .unwrap();

    migrations.run(&pool).await.unwrap();
    admin.assert_upgraded(&pool, &[]).await;
    assert!(state(&pool, &approved).await.unwrap().authenticated);
    assert!(!state(&pool, &pending).await.unwrap().authenticated);
    let first = exchange(&pool, &approved, TV).await.unwrap();
    assert_eq!(first.session.user_id, owner);
    authorize_device(&pool, ID, "654321").await.unwrap();
    let second = exchange(&pool, &pending, TV).await.unwrap();
    assert_eq!(second.session.user_id, user);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn both_approval_methods_share_the_same_failure_limit(pool: PgPool) {
    setup(&pool).await;
    let sam = login(&pool, "Sam").await;
    let c = initiate(&pool, TV).await.unwrap();
    for _ in 0..2 {
        assert!(matches!(
            authorize(&pool, &sam.session, "bad").await,
            Err(QuickError::Invalid)
        ));
    }
    let wrong = if c.code == "000000" {
        "111111"
    } else {
        "000000"
    };
    for _ in 0..3 {
        assert!(matches!(
            authorize_device(&pool, ID, wrong).await,
            Err(QuickError::NotFound)
        ));
    }
    assert!(matches!(
        authorize_device(&pool, ID, &c.code).await,
        Err(QuickError::Limited)
    ));
    assert!(matches!(
        authorize(&pool, &sam.session, &c.code).await,
        Err(QuickError::Limited)
    ));
    assert!(!state(&pool, &c.secret).await.unwrap().authenticated);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn neither_approval_method_can_overwrite_the_other(pool: PgPool) {
    let (owner, user) = setup(&pool).await;
    let alex = login(&pool, "Alex").await;
    let a = initiate(&pool, TV).await.unwrap();
    let b = initiate(&pool, TV).await.unwrap();
    authorize(&pool, &alex.session, &a.code).await.unwrap();
    authorize_device(&pool, ID, &b.code).await.unwrap();
    assert!(matches!(
        authorize_device(&pool, ID, &a.code).await,
        Err(QuickError::NotFound)
    ));
    assert!(matches!(
        authorize(&pool, &alex.session, &b.code).await,
        Err(QuickError::NotFound)
    ));
    assert_eq!(
        exchange(&pool, &a.secret, TV)
            .await
            .unwrap()
            .session
            .user_id,
        owner
    );
    assert_eq!(
        exchange(&pool, &b.secret, TV)
            .await
            .unwrap()
            .session
            .user_id,
        user
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reactivation_and_relinking_cannot_revive_old_approvals(pool: PgPool) {
    let (_, user) = setup(&pool).await;
    let a = initiate(&pool, TV).await.unwrap();
    let b = initiate(&pool, TV).await.unwrap();
    authorize_device(&pool, ID, &a.code).await.unwrap();
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        authorize_device(&pool, ID, &b.code).await,
        Err(QuickError::Forbidden)
    ));
    sqlx::query("UPDATE users SET enabled=true WHERE id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        state(&pool, &a.secret).await,
        Err(QuickError::NotFound)
    ));
    assert!(matches!(
        exchange(&pool, &a.secret, TV).await,
        Err(QuickError::NotFound)
    ));

    authorize_device(&pool, ID, &b.code).await.unwrap();
    sqlx::query("DELETE FROM oidc_identities WHERE user_id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    oidc::link(&pool, ID, "Alex", "fixture".into())
        .await
        .unwrap();
    assert!(matches!(
        state(&pool, &b.secret).await,
        Err(QuickError::NotFound)
    ));
    assert!(matches!(
        exchange(&pool, &b.secret, TV).await,
        Err(QuickError::NotFound)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn disabling_an_account_wins_against_an_exchange_waiting_for_its_lock(pool: PgPool) {
    use std::time::Duration;

    let (_, user) = setup(&pool).await;
    let c = initiate(&pool, TV).await.unwrap();
    authorize_device(&pool, ID, &c.code).await.unwrap();

    let mut disable = pool.begin().await.unwrap();
    sqlx::query("SELECT FROM users WHERE id=$1 FOR UPDATE")
        .bind(user)
        .execute(&mut *disable)
        .await
        .unwrap();
    // Wait until exchange needs the account. Disabling it must still be
    // able to remove the approval without waiting for exchange in turn.
    let waiting = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
             AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
        )
        .fetch_one(&mut *disable)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let mut attempt = std::pin::pin!(exchange(&pool, &c.secret, TV));
    tokio::select! {
        _ = &mut attempt => panic!("exchange completed before the pending account change"),
        () = waiting => (),
        () = tokio::time::sleep(Duration::from_secs(30)) => panic!("exchange never reached the account lock"),
    }
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(user)
        .execute(&mut *disable)
        .await
        .unwrap();
    disable.commit().await.unwrap();
    assert!(matches!(
        attempt.await,
        Err(QuickError::Forbidden | QuickError::NotFound)
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}
