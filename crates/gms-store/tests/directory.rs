// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{Role, create_pending_user, create_user, set_role, setup_admin},
    policy::{self, Grants, Update},
    sessions::{
        Device, Session, SessionError, authenticate, authenticate_admin, directory, profile,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

const PASSWORD: &str = "example password";

async fn admin(pool: &PgPool) -> Session {
    setup_admin(pool, "Owner", PASSWORD.into()).await.unwrap();
    login(pool, "Owner").await
}

async fn login(pool: &PgPool, name: &str) -> Session {
    let device = Device {
        id: "tv",
        name: "Den",
    };
    authenticate(pool, name, PASSWORD.into(), device)
        .await
        .unwrap()
        .session
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn admin_directory_includes_accounts_before_first_login(pool: PgPool) {
    let actor = admin(&pool).await;
    let user = create_pending_user(&pool, actor.user_id, "alex")
        .await
        .unwrap();
    let all = directory(&pool, &actor, None, None).await.unwrap();
    assert_eq!(
        all.iter().map(|p| p.user_id).collect::<Vec<_>>(),
        [user, actor.user_id]
    );
    assert!(all[0].enabled);
    assert!(!all[0].has_password);
    assert_eq!(all[0].last_login, None);
    assert_eq!(all[0].last_activity, None);
    assert!(all[1].has_password);
    assert!(all[1].last_login.is_some());
    assert_eq!(all[1].last_activity, all[1].last_login);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn disabled_profile_retains_current_policy_and_activity(pool: PgPool) -> sqlx::Result<()> {
    let actor = admin(&pool).await;
    let user = create_user(&pool, actor.user_id, "Ben", PASSWORD.into())
        .await
        .unwrap();
    let login = login(&pool, "Ben").await;
    let libraries = [Uuid::from_u128(1), Uuid::from_u128(2)];
    sqlx::query(
        "INSERT INTO libraries(id,name,kind) VALUES ($2,'Shows','shows'), ($1,'Films','movies')",
    )
    .bind(libraries[0])
    .bind(libraries[1])
    .execute(&pool)
    .await?;
    sqlx::query("UPDATE sessions SET created_at='2024-01-02 03:04:05+00' WHERE id=$1")
        .bind(login.id)
        .execute(&pool)
        .await?;
    sqlx::query(
        "WITH movie AS (
             INSERT INTO items(library_id,kind,name) VALUES ($1,'movie','Film') RETURNING id
         )
         INSERT INTO playback_sessions(user_id,session_id,item_id,last_seen_at)
         SELECT $2,$3,id,'2024-01-02 05:12:34.123456+01' FROM movie",
    )
    .bind(libraries[0])
    .bind(user)
    .bind(login.id)
    .execute(&pool)
    .await?;
    policy::update(
        &pool,
        actor.user_id,
        user,
        Update {
            enabled: Some(false),
            enable_content_downloading: Some(false),
            enable_video_playback_transcoding: Some(true),
            grants: Some(Grants {
                all_current: true,
                ids: Vec::new(),
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    for (target, disabled, expected) in [
        (None, None, vec![user, actor.user_id]),
        (None, Some(false), vec![actor.user_id]),
        (None, Some(true), vec![user]),
        (Some(user), Some(false), vec![]),
        (Some(Uuid::nil()), None, vec![]),
    ] {
        let visible = directory(&pool, &actor, target, disabled).await.unwrap();
        assert_eq!(
            visible.iter().map(|p| p.user_id).collect::<Vec<_>>(),
            expected,
            "target={target:?} disabled={disabled:?}"
        );
    }

    let selected = directory(&pool, &actor, Some(user), None).await.unwrap();
    assert_eq!(selected.len(), 1);
    let ben = &selected[0];
    assert_eq!(ben.user_id, user);
    assert_eq!(ben.username, "Ben");
    assert!(!ben.enabled);
    assert!(ben.has_password);
    assert_eq!(ben.libraries, libraries);
    assert!(!ben.enable_content_downloading);
    assert!(ben.enable_video_playback_transcoding);
    assert_eq!(
        ben.last_login.as_deref(),
        Some("2024-01-02T03:04:05.000000Z")
    );
    assert_eq!(
        ben.last_activity.as_deref(),
        Some("2024-01-02T04:12:34.123456Z")
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn demotion_immediately_limits_a_live_session_to_its_own_profile(pool: PgPool) {
    let owner = admin(&pool).await;
    let user = create_user(&pool, owner.user_id, "Ben", PASSWORD.into())
        .await
        .unwrap();
    set_role(&pool, owner.user_id, user, Role::Admin)
        .await
        .unwrap();
    let actor = login(&pool, "Ben").await;
    set_role(&pool, owner.user_id, user, Role::User)
        .await
        .unwrap();
    let visible = directory(&pool, &actor, None, None).await.unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].user_id, user);
    assert_eq!(visible[0].role, Role::User);
    for target in [owner.user_id, Uuid::nil()] {
        assert!(
            directory(&pool, &actor, Some(target), None)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_sessions_are_rejected_even_when_the_filter_matches_nobody(
    pool: PgPool,
) -> sqlx::Result<()> {
    let actor = admin(&pool).await;
    for change in [
        "UPDATE users SET enabled=false",
        "UPDATE users SET enabled=true; UPDATE sessions SET revoked_at=now()",
        "UPDATE sessions SET revoked_at=NULL, created_at=now() - interval '1 day', expires_at=now()",
    ] {
        sqlx::raw_sql(change).execute(&pool).await?;
        assert!(
            matches!(
                directory(&pool, &actor, Some(Uuid::nil()), None).await,
                Err(SessionError::Unauthorized)
            ),
            "{change}"
        );
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn admin_browser_sessions_cannot_read_api_profiles(pool: PgPool) {
    setup_admin(&pool, "Owner", PASSWORD.into()).await.unwrap();
    let browser = authenticate_admin(&pool, "Owner", PASSWORD.into(), Uuid::nil())
        .await
        .unwrap();
    assert!(matches!(
        profile(&pool, &browser.session).await,
        Err(SessionError::Unauthorized)
    ));
}
