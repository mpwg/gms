// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{self, AccountError, Role},
    activation,
    administration::{User, detail, list},
    limits::{self, Limits},
    metadata,
    policy::{self, Update},
    sessions::{self, Device},
};
use sqlx::PgPool;
use uuid::Uuid;

async fn setup(pool: &PgPool) -> (Uuid, Uuid) {
    let operator = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let user = accounts::create_pending_user(pool, operator, "alex")
        .await
        .unwrap();
    (operator, user)
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn account_status_includes_only_live_invitations_and_requires_an_enabled_admin(pool: PgPool) {
    let (operator, user) = setup(&pool).await;
    let pending = User {
        id: user,
        username: "alex".into(),
        role: Role::User,
        enabled: true,
        has_password: false,
        invitation_expires: None,
    };
    let users = list(&pool, operator).await.unwrap();
    assert_eq!(users.len(), 2);
    assert_eq!(users[0], pending);
    assert_eq!(users[1].role, Role::Admin);
    assert!(users[1].has_password);
    assert!(matches!(
        detail(&pool, operator, Uuid::nil()).await,
        Err(AccountError::NotFound)
    ));

    activation::issue(&pool, operator, user).await.unwrap();
    let invited = detail(&pool, operator, user).await.unwrap();
    let expiry = invited.user.invitation_expires.as_deref().unwrap();
    assert!(expiry.contains('T') && expiry.ends_with('Z'));
    assert_eq!(list(&pool, operator).await.unwrap()[0], invited.user);
    sqlx::query("UPDATE activation_tokens SET expires_at=now() WHERE user_id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(detail(&pool, operator, user).await.unwrap().user, pending);
    assert_eq!(list(&pool, operator).await.unwrap()[0], pending);

    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(operator)
        .execute(&pool)
        .await
        .unwrap();
    for outsider in [operator, user, Uuid::new_v4()] {
        assert!(matches!(
            list(&pool, outsider).await,
            Err(AccountError::Forbidden)
        ));
        for requested in [user, Uuid::nil()] {
            assert!(matches!(
                detail(&pool, outsider, requested).await,
                Err(AccountError::Forbidden)
            ));
        }
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn form_shows_explicit_grants_and_preferences_separately_from_defaults(pool: PgPool) {
    let (operator, user) = setup(&pool).await;
    let empty = detail(&pool, operator, user).await.unwrap();
    assert_eq!(empty.language, None);
    assert_eq!(empty.limits, Limits::default());
    assert!(empty.libraries.is_empty() && empty.grants.is_empty() && empty.devices.is_empty());

    let movies = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Movies','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let shows: Uuid = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Archive','shows') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    accounts::set_grant(&pool, operator, user, movies, true)
        .await
        .unwrap();
    metadata::set_language(&pool, user, Some("de-CH"))
        .await
        .unwrap();
    let browser = sessions::authenticate_admin(&pool, "Robin", "fixture".into(), Uuid::new_v4())
        .await
        .unwrap();
    let expected = Limits {
        max_streams: Some(3),
        remote_bitrate: Some(12_000_000),
    };
    limits::set(&pool, &browser.session, user, expected)
        .await
        .unwrap();
    let form = detail(&pool, operator, user).await.unwrap();
    assert_eq!(form.language.as_deref(), Some("de-ch"));
    assert_eq!(form.limits, expected);
    assert_eq!(form.grants, [movies]);
    assert_eq!(
        form.libraries.iter().map(|l| l.id).collect::<Vec<_>>(),
        [shows, movies]
    );
    assert!(form.devices.is_empty());
    metadata::set_language(&pool, user, None).await.unwrap();
    accounts::set_role(&pool, operator, user, Role::Admin)
        .await
        .unwrap();
    let promoted = detail(&pool, operator, user).await.unwrap();
    assert_eq!(promoted.language, None);
    assert_eq!(promoted.user.role, Role::Admin);
    assert_eq!(promoted.grants, [movies]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn devices_are_scoped_to_the_target_and_only_reveal_live_session_handles(pool: PgPool) {
    let (operator, user) = setup(&pool).await;
    let token = activation::issue(&pool, operator, user).await.unwrap();
    activation::redeem(&pool, &token, "fixture".into())
        .await
        .unwrap();
    let browser = sessions::authenticate_admin(&pool, "Robin", "fixture".into(), Uuid::new_v4())
        .await
        .unwrap();
    let admin = detail(&pool, operator, operator).await.unwrap();
    assert_eq!(admin.devices.len(), 1);
    assert!(admin.devices[0].admin_browser);
    assert_eq!(admin.devices[0].session_id, browser.session.id);

    let login = |id| {
        sessions::authenticate(
            &pool,
            "alex",
            "fixture".into(),
            Device {
                id,
                name: "Living room",
            },
        )
    };
    let expired = login("old").await.unwrap();
    sqlx::query(
        "UPDATE sessions SET created_at=now()-interval '2 hours',
                expires_at=now()-interval '1 hour' WHERE id=$1",
    )
    .bind(expired.session.id)
    .execute(&pool)
    .await
    .unwrap();
    login("screen").await.unwrap();
    let current = login("screen").await.unwrap();
    let form = detail(&pool, operator, user).await.unwrap();
    assert!(form.user.has_password);
    assert_eq!(form.user.invitation_expires, None);
    assert_eq!(form.devices.len(), 1);
    let device = &form.devices[0];
    assert_eq!(device.session_id, current.session.id);
    assert_eq!(device.name, "Living room");
    assert!(!device.admin_browser);
    assert!(device.created_at.contains('T') && device.created_at.ends_with('Z'));
    sessions::revoke(&pool, operator, device.session_id)
        .await
        .unwrap();
    assert!(
        detail(&pool, operator, user)
            .await
            .unwrap()
            .devices
            .is_empty()
    );
    activation::issue(&pool, operator, user).await.unwrap();
    let reset = detail(&pool, operator, user).await.unwrap();
    assert!(reset.user.has_password && reset.user.invitation_expires.is_some());
    policy::update(
        &pool,
        operator,
        user,
        Update {
            enabled: Some(false),
            ..Update::default()
        },
    )
    .await
    .unwrap();
    let disabled = detail(&pool, operator, user).await.unwrap();
    assert!(!disabled.user.enabled);
    assert_eq!(disabled.user.invitation_expires, None);
    assert_eq!(list(&pool, operator).await.unwrap()[0], disabled.user);
}
