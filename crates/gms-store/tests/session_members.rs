// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{AccountError, Role, can_read, create_user, set_grant, set_role, setup_admin},
    session_control::authorize,
    session_members::change,
    sessions::{Device, Session, SessionError, authenticate, authenticate_admin},
};
use sqlx::PgPool;
use uuid::Uuid;

const PASSWORD: &str = "example password";

async fn login(pool: &PgPool, username: &str, id: &str) -> Session {
    authenticate(
        pool,
        username,
        PASSWORD.into(),
        Device { id, name: "Player" },
    )
    .await
    .unwrap()
    .session
}

async fn setup(pool: &PgPool) -> (Session, Session, Session) {
    let admin = setup_admin(pool, "Admin", PASSWORD.into()).await.unwrap();
    for username in ["Viewer", "Guest"] {
        create_user(pool, admin, username, PASSWORD.into())
            .await
            .unwrap();
    }
    (
        login(pool, "Admin", "tablet").await,
        login(pool, "Viewer", "tv").await,
        login(pool, "Guest", "phone").await,
    )
}

async fn members(pool: &PgPool, target: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT user_id FROM session_members WHERE session_id=$1 ORDER BY user_id")
        .bind(target)
        .fetch_all(pool)
        .await
        .unwrap()
}

// Jellyfin 12.4.0, POST /Sessions/{sessionId}/User/{userId} with synthetic
// accounts. A repeat POST by an administrator returned 204 and one entry.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn admin_adds_a_member_once_to_the_selected_login(pool: PgPool) {
    let (admin, tv, guest) = setup(&pool).await;
    let other = login(&pool, "Viewer", "laptop").await;
    for _ in 0..2 {
        change(&pool, &admin, tv.id, guest.user_id, true)
            .await
            .unwrap();
        assert_eq!(members(&pool, tv.id).await, [guest.user_id]);
    }
    assert!(members(&pool, other.id).await.is_empty());
}

// Jellyfin 12.4.0 refused POST from both the ordinary session owner and
// the candidate member (403). GMS checks the current role on every request.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_current_administrators_can_add_members(pool: PgPool) {
    let (admin, tv, guest) = setup(&pool).await;
    for actor in [&tv, &guest] {
        assert!(matches!(
            change(&pool, actor, tv.id, guest.user_id, true).await,
            Err(AccountError::Forbidden)
        ));
    }
    assert!(members(&pool, tv.id).await.is_empty());

    set_role(&pool, admin.user_id, tv.user_id, Role::Admin)
        .await
        .unwrap();
    change(&pool, &tv, tv.id, guest.user_id, true)
        .await
        .unwrap();
    let promoted = login(&pool, "Viewer", "remote").await;
    set_role(&pool, admin.user_id, tv.user_id, Role::User)
        .await
        .unwrap();
    assert!(matches!(
        change(&pool, &promoted, tv.id, guest.user_id, true).await,
        Err(AccountError::Forbidden)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn membership_grants_neither_library_access_nor_remote_control(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (admin, tv, guest) = setup(&pool).await;
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    set_grant(&pool, admin.user_id, tv.user_id, library, true)
        .await
        .unwrap();
    change(&pool, &admin, tv.id, guest.user_id, true)
        .await
        .unwrap();
    assert_eq!(members(&pool, tv.id).await, [guest.user_id]);
    assert!(can_read(&pool, tv.user_id, library).await.unwrap());
    assert!(!can_read(&pool, guest.user_id, library).await.unwrap());
    assert!(matches!(
        authorize(&pool, &guest, tv.id).await,
        Err(SessionError::Forbidden)
    ));
    Ok(())
}

// Jellyfin 12.4.0, DELETE /Sessions/{sessionId}/User/{userId}. An admin,
// the owner and the guest leaving their own membership received 204.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn removal_is_idempotent_for_admin_owner_and_departing_guest(pool: PgPool) {
    let (admin, tv, guest) = setup(&pool).await;
    let owner = login(&pool, "Viewer", "remote").await;
    for actor in [&admin, &owner, &guest] {
        change(&pool, &admin, tv.id, guest.user_id, true)
            .await
            .unwrap();
        assert_eq!(members(&pool, tv.id).await, [guest.user_id]);
        for _ in 0..2 {
            change(&pool, actor, tv.id, guest.user_id, false)
                .await
                .unwrap();
            assert!(members(&pool, tv.id).await.is_empty());
        }
    }
    change(&pool, &owner, tv.id, Uuid::nil(), false)
        .await
        .unwrap();
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_guest_cannot_remove_another_member(pool: PgPool) {
    let (admin, tv, guest) = setup(&pool).await;
    change(&pool, &admin, tv.id, admin.user_id, true)
        .await
        .unwrap();
    for joined in [false, true] {
        if joined {
            change(&pool, &admin, tv.id, guest.user_id, true)
                .await
                .unwrap();
        }
        assert!(matches!(
            change(&pool, &guest, tv.id, admin.user_id, false).await,
            Err(AccountError::Forbidden)
        ));
        assert!(members(&pool, tv.id).await.contains(&admin.user_id));
    }
}

// Jellyfin 12.4.0 returned 400 for an unknown addition. GMS also excludes
// disabled users and never duplicates the primary owner in AdditionalUsers.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn additions_require_a_distinct_enabled_member(pool: PgPool) -> sqlx::Result<()> {
    let (admin, tv, guest) = setup(&pool).await;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(guest.user_id)
        .execute(&pool)
        .await?;
    for user in [guest.user_id, Uuid::nil(), tv.user_id] {
        assert!(
            matches!(
                change(&pool, &admin, tv.id, user, true).await,
                Err(AccountError::Invalid)
            ),
            "user {user}"
        );
    }
    assert!(members(&pool, tv.id).await.is_empty());
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn both_parties_need_live_api_logins_and_enabled_accounts(pool: PgPool) -> sqlx::Result<()> {
    let (admin, tv, guest) = setup(&pool).await;
    let browser = authenticate_admin(&pool, "Admin", PASSWORD.into(), Uuid::nil())
        .await
        .unwrap()
        .session;
    let expired = login(&pool, "Admin", "old").await;
    sqlx::query(
        "UPDATE sessions SET created_at=now()-interval '1 day', expires_at=now() WHERE id=$1",
    )
    .bind(expired.id)
    .execute(&pool)
    .await?;
    let replacement = login(&pool, "Admin", "tablet").await;
    let mut forged = login(&pool, "Admin", "desktop").await;
    forged.device_id = tv.device_id;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(tv.user_id)
        .execute(&pool)
        .await?;
    for add in [true, false] {
        for target in [browser.id, expired.id, admin.id, tv.id, Uuid::nil()] {
            assert!(
                matches!(
                    change(&pool, &replacement, target, guest.user_id, add).await,
                    Err(AccountError::NotFound)
                ),
                "target {target}"
            );
        }
        for actor in [&browser, &expired, &admin, &tv, &forged] {
            assert!(
                matches!(
                    change(&pool, actor, guest.id, actor.user_id, add).await,
                    Err(AccountError::Forbidden)
                ),
                "actor {}",
                actor.id
            );
        }
    }
    Ok(())
}
