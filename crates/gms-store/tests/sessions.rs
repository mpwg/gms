// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_auth::token_digest;
use gms_store::{
    accounts::{Role, create_user, set_role, setup_admin},
    sessions::{Device, Login, SessionError, authenticate, logout, resolve, revoke},
};
use sqlx::PgPool;
use uuid::Uuid;

const DEVICE: Device<'static> = Device {
    id: "tv-1",
    name: "Den",
};
const PASSWORD: &str = "example password";

async fn admin(pool: &PgPool) -> Uuid {
    setup_admin(pool, "Renée", PASSWORD.into()).await.unwrap()
}

async fn login(pool: &PgPool, name: &str) -> Login {
    authenticate(pool, name, PASSWORD.into(), DEVICE)
        .await
        .unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn login_uses_the_canonical_name_and_only_persists_a_digest(pool: PgPool) {
    let owner = admin(&pool).await;
    let login = login(&pool, "  RENE\u{301}E ").await;
    let session = resolve(&pool, &login.token, Some(DEVICE.id)).await.unwrap();
    assert_eq!(session.id, login.session.id);
    assert_eq!(session.user_id, owner);
    assert_eq!(session.username, "Renée");
    assert_eq!(session.role, Role::Admin);
    assert_eq!(session.device_id, login.session.device_id);
    assert_eq!(session.external_id, DEVICE.id);
    assert_eq!(session.device_name, DEVICE.name);
    let (digest, lifetime): (Vec<u8>, bool) = sqlx::query_as(
        "SELECT token_digest, expires_at = created_at + interval '30 days'
         FROM sessions WHERE id = $1",
    )
    .bind(session.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(digest, token_digest(&login.token));
    assert!(lifetime);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn failed_logins_leave_no_sessions_or_devices(pool: PgPool) {
    admin(&pool).await;
    for (name, password) in [
        ("Renée", "wrong"),
        ("missing", PASSWORD),
        ("bad\0name", PASSWORD),
    ] {
        assert!(matches!(
            authenticate(&pool, name, password.into(), DEVICE).await,
            Err(SessionError::Unauthorized)
        ));
    }
    for device in [
        Device { id: "  ", ..DEVICE },
        Device {
            id: "bad\0id",
            ..DEVICE
        },
        Device {
            name: "bad\0name",
            ..DEVICE
        },
    ] {
        assert!(matches!(
            authenticate(&pool, "Renée", PASSWORD.into(), device).await,
            Err(SessionError::InvalidDevice)
        ));
    }
    let records: (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM devices), (SELECT count(*) FROM sessions)")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(records, (0, 0));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_concurrent_password_change_invalidates_the_pending_login(pool: PgPool) {
    admin(&pool).await;
    let updated = gms_auth::hash_password("replacement".into()).await.unwrap();
    let mut change = pool.begin().await.unwrap();
    sqlx::query("UPDATE credentials SET password_hash = $1")
        .bind(updated)
        .execute(&mut *change)
        .await
        .unwrap();

    // Let authentication read the previous committed credential. Commit the
    // change only when PostgreSQL reports that the login needs our lock.
    let wait_for_lock = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_locks
             WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
        )
        .fetch_one(&mut *change)
        .await
        .unwrap()
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    let mut attempt = std::pin::pin!(authenticate(&pool, "Renée", PASSWORD.into(), DEVICE));
    tokio::select! {
        _ = &mut attempt => panic!("login completed before the pending password change"),
        () = wait_for_lock => (),
        () = tokio::time::sleep(std::time::Duration::from_secs(30)) => panic!("login never reached the credential lock"),
    }
    change.commit().await.unwrap();
    assert!(matches!(attempt.await, Err(SessionError::Unauthorized)));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn device_identity_is_scoped_to_the_account(pool: PgPool) {
    let owner = admin(&pool).await;
    let other = create_user(&pool, owner, "Alex", PASSWORD.into())
        .await
        .unwrap();
    let first = login(&pool, "Renée").await;
    let second = authenticate(
        &pool,
        "Renée",
        PASSWORD.into(),
        Device {
            name: "Kitchen",
            ..DEVICE
        },
    )
    .await
    .unwrap();
    let third = login(&pool, "Alex").await;
    assert_ne!(first.session.id, second.session.id);
    assert_eq!(first.session.device_id, second.session.device_id);
    assert_ne!(second.session.device_id, third.session.device_id);
    let session = resolve(&pool, &second.token, None).await.unwrap();
    assert_eq!(session.device_name, "Kitchen");
    let session = resolve(&pool, &third.token, None).await.unwrap();
    assert_eq!(session.user_id, other);
    assert_eq!(session.device_name, DEVICE.name);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn logout_requires_the_right_device_and_revokes_only_the_current_token(pool: PgPool) {
    admin(&pool).await;
    let first = login(&pool, "Renée").await;
    let second = authenticate(
        &pool,
        "Renée",
        PASSWORD.into(),
        Device {
            id: "tablet",
            name: "Tablet",
        },
    )
    .await
    .unwrap();
    for (token, device) in [
        ("unknown", None),
        (first.token.as_str(), Some("tv-2")),
        (first.token.as_str(), Some("bad\0id")),
    ] {
        assert!(matches!(
            resolve(&pool, token, device).await,
            Err(SessionError::Unauthorized)
        ));
        assert!(matches!(
            logout(&pool, token, device).await,
            Err(SessionError::Unauthorized)
        ));
    }
    let (a, b) = tokio::join!(
        logout(&pool, &first.token, Some(DEVICE.id)),
        logout(&pool, &first.token, None)
    );
    assert!(matches!(
        (a, b),
        (Ok(()), Err(SessionError::Unauthorized)) | (Err(SessionError::Unauthorized), Ok(()))
    ));
    assert!(matches!(
        resolve(&pool, &first.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(resolve(&pool, &second.token, None).await.is_ok());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn replacing_a_login_on_the_same_device_invalidates_the_previous_token(pool: PgPool) {
    admin(&pool).await;
    let first = login(&pool, "Renée").await;
    let replacement = login(&pool, "Renée").await;
    assert_eq!(first.session.device_id, replacement.session.device_id);
    assert!(matches!(
        resolve(&pool, &first.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(resolve(&pool, &replacement.token, None).await.is_ok());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn disabled_accounts_cannot_login_use_sessions_or_act_as_admin(pool: PgPool) {
    let owner = admin(&pool).await;
    let active = login(&pool, "Renée").await;
    sqlx::query("UPDATE users SET enabled = false WHERE id = $1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        authenticate(&pool, "Renée", PASSWORD.into(), DEVICE).await,
        Err(SessionError::Forbidden)
    ));
    assert!(matches!(
        authenticate(&pool, "Renée", "invalid".into(), DEVICE).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(matches!(
        resolve(&pool, &active.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(matches!(
        logout(&pool, &active.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(matches!(
        revoke(&pool, owner, active.session.id).await,
        Err(SessionError::Forbidden)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn revocation_uses_the_current_administrator_role(pool: PgPool) {
    let owner = admin(&pool).await;
    let user = create_user(&pool, owner, "Alex", PASSWORD.into())
        .await
        .unwrap();
    let target = login(&pool, "Renée").await;
    let actor = login(&pool, "Alex").await;
    assert!(matches!(
        revoke(&pool, user, target.session.id).await,
        Err(SessionError::Forbidden)
    ));
    assert!(resolve(&pool, &target.token, None).await.is_ok());
    set_role(&pool, owner, user, Role::Admin).await.unwrap();
    assert_eq!(
        resolve(&pool, &actor.token, None).await.unwrap().role,
        Role::Admin
    );
    revoke(&pool, user, target.session.id).await.unwrap();
    assert!(matches!(
        resolve(&pool, &target.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(resolve(&pool, &actor.token, None).await.is_ok());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn expired_sessions_fail_at_lookup_logout_and_revocation(pool: PgPool) {
    let owner = admin(&pool).await;
    let active = login(&pool, "Renée").await;
    sqlx::query("UPDATE sessions SET created_at = now() - interval '30 days', expires_at = now()")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        resolve(&pool, &active.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(matches!(
        logout(&pool, &active.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(matches!(
        revoke(&pool, owner, active.session.id).await,
        Err(SessionError::Unauthorized)
    ));
}
