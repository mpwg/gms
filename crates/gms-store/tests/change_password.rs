// SPDX-License-Identifier: AGPL-3.0-or-later

//! #102. Local authorization and revocation for UpdateUserPassword.
//! Jellyfin 12.4.0, two-device observation using POST /Users/Password and
//! GET /Users/Me. A self-change keeps the requesting session only. An
//! administrator changing another account's password ends both sessions.

use gms_store::{
    accounts::{create_pending_user, create_user, setup_admin},
    activation::{ActivationError, change_password, issue, redeem},
    sessions::{self, Device, Login, SessionError},
};
use sqlx::PgPool;
use uuid::Uuid;

async fn login(pool: &PgPool, name: &str, password: &str, id: &str) -> Result<Login, SessionError> {
    sessions::authenticate(pool, name, password.into(), Device { id, name: "Screen" }).await
}

async fn admin(pool: &PgPool) -> Login {
    setup_admin(pool, "Owner", "admin".into()).await.unwrap();
    login(pool, "Owner", "admin", "phone").await.unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn self_change_keeps_only_the_requesting_session_and_invalidates_the_grant(pool: PgPool) {
    let owner = setup_admin(&pool, "Owner", "admin".into()).await.unwrap();
    let user = create_user(&pool, owner, "Alex", "before".into())
        .await
        .unwrap();
    let first = login(&pool, "Alex", "before", "phone").await.unwrap();
    let second = login(&pool, "Alex", "before", "tablet").await.unwrap();
    let grant = issue(&pool, owner, user).await.unwrap();

    change_password(
        &pool,
        &first.session,
        user,
        Some("before".into()),
        "after".into(),
    )
    .await
    .unwrap();

    let active = sessions::resolve(&pool, &first.token, Some("phone"))
        .await
        .unwrap();
    assert_eq!(active.id, first.session.id);
    assert!(matches!(
        sessions::resolve(&pool, &second.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(matches!(
        redeem(&pool, &grant, "from link".into()).await,
        Err(ActivationError::Invalid)
    ));
    assert!(matches!(
        login(&pool, "Alex", "before", "phone").await,
        Err(SessionError::Unauthorized)
    ));
    assert_eq!(
        login(&pool, "Alex", "after", "phone")
            .await
            .unwrap()
            .session
            .user_id,
        user
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn even_an_admin_needs_the_current_password_for_self_service(pool: PgPool) {
    let owner = admin(&pool).await;
    let actor = &owner.session;
    let link = issue(&pool, actor.user_id, actor.user_id).await.unwrap();
    for current in [None, Some("wrong".into())] {
        assert!(matches!(
            change_password(&pool, actor, actor.user_id, current, "after".into()).await,
            Err(ActivationError::Forbidden)
        ));
    }
    assert!(matches!(
        change_password(
            &pool,
            actor,
            actor.user_id,
            Some("admin".into()),
            String::new()
        )
        .await,
        Err(ActivationError::Invalid)
    ));
    sessions::resolve(&pool, &owner.token, None).await.unwrap();
    login(&pool, "Owner", "admin", "tablet").await.unwrap();
    redeem(&pool, &link, "from link".into()).await.unwrap();
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_an_admin_can_assign_another_enabled_users_password(pool: PgPool) {
    let owner = admin(&pool).await;
    let actor = &owner.session;
    let user = create_pending_user(&pool, actor.user_id, "Alex")
        .await
        .unwrap();
    change_password(&pool, actor, user, None, "first".into())
        .await
        .unwrap();
    let alex = login(&pool, "Alex", "first", "tablet").await.unwrap();
    let phone = login(&pool, "Alex", "first", "phone").await.unwrap();
    for target in [actor.user_id, Uuid::nil()] {
        assert!(matches!(
            change_password(
                &pool,
                &alex.session,
                target,
                Some("first".into()),
                "other".into()
            )
            .await,
            Err(ActivationError::Forbidden)
        ));
    }
    let grant = issue(&pool, actor.user_id, user).await.unwrap();
    change_password(&pool, actor, user, None, "second".into())
        .await
        .unwrap();
    for token in [alex.token, phone.token] {
        assert!(matches!(
            sessions::resolve(&pool, &token, None).await,
            Err(SessionError::Unauthorized)
        ));
    }
    assert!(matches!(
        redeem(&pool, &grant, "from link".into()).await,
        Err(ActivationError::Invalid)
    ));
    sessions::resolve(&pool, &owner.token, None).await.unwrap();
    login(&pool, "Alex", "second", "tablet").await.unwrap();
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    for target in [user, Uuid::nil()] {
        assert!(matches!(
            change_password(&pool, actor, target, None, "other".into()).await,
            Err(ActivationError::NotFound)
        ));
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn an_admin_browser_or_stale_session_cannot_assign_passwords(
    pool: PgPool,
) -> sqlx::Result<()> {
    let owner = admin(&pool).await;
    let user = create_pending_user(&pool, owner.session.user_id, "Alex")
        .await
        .unwrap();
    let browser = sessions::authenticate_admin(&pool, "Owner", "admin".into(), Uuid::nil())
        .await
        .unwrap();
    assert!(matches!(
        change_password(&pool, &browser.session, user, None, "new".into()).await,
        Err(ActivationError::Forbidden)
    ));
    for change in [
        "UPDATE users SET enabled=false WHERE username='Owner'",
        "UPDATE users SET enabled=true; UPDATE sessions SET revoked_at=now()",
        "UPDATE sessions SET revoked_at=NULL, created_at=now() - interval '1 day', expires_at=now()",
    ] {
        sqlx::raw_sql(change).execute(&pool).await?;
        assert!(
            matches!(
                change_password(&pool, &owner.session, user, None, "new".into()).await,
                Err(ActivationError::Forbidden)
            ),
            "{change}"
        );
    }
    assert!(matches!(
        login(&pool, "Alex", "new", "tablet").await,
        Err(SessionError::Unauthorized)
    ));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn failed_session_revocation_preserves_the_password_and_grant(
    pool: PgPool,
) -> sqlx::Result<()> {
    let owner = admin(&pool).await;
    let other = login(&pool, "Owner", "admin", "tablet").await.unwrap();
    let actor = &owner.session;
    let grant = issue(&pool, actor.user_id, actor.user_id).await.unwrap();
    sqlx::query("ALTER TABLE sessions ADD CONSTRAINT fixture_failure CHECK (revoked_at IS NULL)")
        .execute(&pool)
        .await?;
    let result = change_password(
        &pool,
        actor,
        actor.user_id,
        Some("admin".into()),
        "after".into(),
    )
    .await;
    assert!(matches!(result, Err(ActivationError::Unavailable)));
    sqlx::query("ALTER TABLE sessions DROP CONSTRAINT fixture_failure")
        .execute(&pool)
        .await?;
    sessions::resolve(&pool, &owner.token, None).await.unwrap();
    sessions::resolve(&pool, &other.token, None).await.unwrap();
    login(&pool, "Owner", "admin", "tablet").await.unwrap();
    redeem(&pool, &grant, "from link".into()).await.unwrap();
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn concurrent_self_changes_cannot_both_use_the_previous_password(pool: PgPool) {
    let owner = admin(&pool).await;
    let browser = sessions::authenticate_admin(&pool, "Owner", "admin".into(), Uuid::nil())
        .await
        .unwrap();
    let actor = &owner.session;
    let (first, second) = tokio::join!(
        change_password(
            &pool,
            actor,
            actor.user_id,
            Some("admin".into()),
            "first".into()
        ),
        change_password(
            &pool,
            actor,
            actor.user_id,
            Some("admin".into()),
            "second".into()
        ),
    );
    let password = match (first, second) {
        (Ok(()), Err(ActivationError::Forbidden)) => "first",
        (Err(ActivationError::Forbidden), Ok(())) => "second",
        other => panic!("expected exactly one change, got {other:?}"),
    };
    sessions::resolve(&pool, &owner.token, None).await.unwrap();
    assert!(matches!(
        sessions::resolve_admin(&pool, &browser.token).await,
        Err(SessionError::Unauthorized)
    ));
    login(&pool, "Owner", password, "tablet").await.unwrap();
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_pending_change_rechecks_role_session_and_credential_after_waiting(
    pool: PgPool,
) -> sqlx::Result<()> {
    let owner = admin(&pool).await;
    let user = create_user(&pool, owner.session.user_id, "Alex", "before".into())
        .await
        .unwrap();
    for change in [
        "UPDATE credentials SET password_hash=(SELECT password_hash FROM credentials
             JOIN users ON user_id=id WHERE username='Owner')
         WHERE user_id=(SELECT id FROM users WHERE username='Alex')",
        "UPDATE sessions SET revoked_at=now()",
        "UPDATE users SET role='user' WHERE username='Owner'",
    ] {
        sqlx::query("UPDATE sessions SET revoked_at=NULL")
            .execute(&pool)
            .await?;
        let mut pending = pool.begin().await?;
        sqlx::query(change).execute(&mut *pending).await?;
        let wait_for_lock = async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM pg_locks WHERE NOT granted
                 AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",
            )
            .fetch_one(&mut *pending)
            .await
            .unwrap()
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        let mut attempt = std::pin::pin!(change_password(
            &pool,
            &owner.session,
            user,
            None,
            "after".into()
        ));
        tokio::select! {
            result = &mut attempt => panic!("change completed before the pending update: {result:?}"),
            () = wait_for_lock => (),
            () = tokio::time::sleep(std::time::Duration::from_secs(30)) => panic!("change did not wait for the pending update"),
        }
        pending.commit().await?;
        assert!(
            matches!(attempt.await, Err(ActivationError::Forbidden)),
            "{change}"
        );
    }
    Ok(())
}
