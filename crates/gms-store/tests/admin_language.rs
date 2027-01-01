// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{self, Role},
    administration::detail,
    metadata::{Error, set_language, set_user_language},
    policy::{self, Update},
};
use sqlx::PgPool;
use uuid::Uuid;

async fn setup(pool: &PgPool) -> (Uuid, Uuid) {
    let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let user = accounts::create_pending_user(pool, admin, "Alex")
        .await
        .unwrap();
    (admin, user)
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn administrator_and_viewer_edit_the_same_preference_without_affecting_other_accounts(
    pool: PgPool,
) {
    let (admin, user) = setup(&pool).await;
    let language = async |target| detail(&pool, admin, target).await.unwrap().language;
    set_language(&pool, user, Some("fr-CA")).await.unwrap();
    assert_eq!(language(user).await.as_deref(), Some("fr-ca"));
    set_user_language(&pool, admin, user, Some("de-CH"))
        .await
        .unwrap();
    assert_eq!(
        set_user_language(&pool, admin, user, Some("de_CH")).await,
        Err(Error::Invalid)
    );
    assert_eq!(language(user).await.as_deref(), Some("de-ch"));
    assert_eq!(language(admin).await, None);

    set_user_language(&pool, admin, admin, Some("en"))
        .await
        .unwrap();
    for _ in 0..2 {
        set_user_language(&pool, admin, user, None).await.unwrap();
        assert_eq!(language(user).await, None);
    }
    assert_eq!(language(admin).await.as_deref(), Some("en"));
    for value in [Some("de"), None] {
        assert_eq!(
            set_user_language(&pool, admin, Uuid::nil(), value).await,
            Err(Error::Invalid)
        );
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_enabled_admins_can_manage_another_account_even_if_the_target_is_disabled(
    pool: PgPool,
) {
    let (admin, user) = setup(&pool).await;
    let disabled = accounts::create_pending_user(&pool, admin, "Lee")
        .await
        .unwrap();
    policy::update(
        &pool,
        admin,
        disabled,
        Update {
            role: Some(Role::Admin),
            enabled: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    set_user_language(&pool, admin, disabled, Some("fr"))
        .await
        .unwrap();
    for actor in [user, disabled, Uuid::nil()] {
        for (target, value) in [
            (disabled, None),
            (user, Some("en")),
            (Uuid::nil(), Some("")),
        ] {
            assert_eq!(
                set_user_language(&pool, actor, target, value).await,
                Err(Error::Forbidden)
            );
        }
    }
    assert_eq!(
        set_language(&pool, disabled, None).await,
        Err(Error::Forbidden)
    );
    assert_eq!(detail(&pool, admin, user).await.unwrap().language, None);
    assert_eq!(
        detail(&pool, admin, disabled)
            .await
            .unwrap()
            .language
            .as_deref(),
        Some("fr")
    );
    set_user_language(&pool, admin, disabled, None)
        .await
        .unwrap();
    assert_eq!(detail(&pool, admin, disabled).await.unwrap().language, None);
}
