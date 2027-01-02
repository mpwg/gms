// SPDX-License-Identifier: AGPL-3.0-or-later

mod legacy_login;

use gms_store::{
    accounts::{
        AccountError, Role, create_pending_user, create_user, delete_user, set_role, setup_admin,
        update_user,
    },
    sessions::{self, Device, Session, SessionError},
    startup,
    user_configuration::{Configuration, SubtitleMode},
};
use sqlx::{PgPool, types::Json};
use uuid::Uuid;

const PASSWORD: &str = "example password";

async fn login(pool: &PgPool, name: &str) -> Session {
    let device = Device {
        id: "tv",
        name: "Den",
    };
    sessions::authenticate(pool, name, PASSWORD.into(), device)
        .await
        .unwrap()
        .session
}

async fn owner(pool: &PgPool) -> Session {
    setup_admin(pool, "Owner", PASSWORD.into()).await.unwrap();
    login(pool, "Owner").await
}

async fn second_admin(pool: &PgPool, owner: &Session) -> Session {
    let user = create_user(pool, owner.user_id, "Alex", PASSWORD.into())
        .await
        .unwrap();
    set_role(pool, owner.user_id, user, Role::Admin)
        .await
        .unwrap();
    login(pool, "Alex").await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn renaming_keeps_identity_credentials_and_live_sessions(pool: PgPool) {
    let admin = owner(&pool).await;
    let user = create_user(&pool, admin.user_id, "Alex", PASSWORD.into())
        .await
        .unwrap();
    let viewer = login(&pool, "Alex").await;

    update_user(&pool, &admin, admin.user_id, Some("Robin"), None)
        .await
        .unwrap();
    update_user(&pool, &admin, user, Some("  Straße  "), None)
        .await
        .unwrap();
    assert_eq!(
        sessions::profile(&pool, &admin).await.unwrap().username,
        "Robin"
    );
    let profile = sessions::profile(&pool, &viewer).await.unwrap();
    assert_eq!(profile.username, "Straße");
    assert_eq!(profile.role, Role::User);
    assert_eq!(login(&pool, "STRASSE").await.user_id, user);
    let device = Device {
        id: "tablet",
        name: "Tablet",
    };
    assert!(matches!(
        sessions::authenticate(&pool, "Alex", PASSWORD.into(), device).await,
        Err(SessionError::Unauthorized)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn rename_applies_creation_rules_and_preserves_the_old_name_on_failure(pool: PgPool) {
    let admin = owner(&pool).await;
    create_pending_user(&pool, admin.user_id, "Straße")
        .await
        .unwrap();
    for invalid in ["  ", "null\0byte", &"ä".repeat(129)] {
        assert!(
            matches!(
                update_user(&pool, &admin, admin.user_id, Some(invalid), None).await,
                Err(AccountError::Invalid)
            ),
            "{invalid:?}"
        );
    }
    assert!(matches!(
        update_user(&pool, &admin, admin.user_id, Some(" STRASSE "), None).await,
        Err(AccountError::Duplicate)
    ));
    assert_eq!(
        sessions::profile(&pool, &admin).await.unwrap().username,
        "Owner"
    );
    assert!(matches!(
        update_user(&pool, &admin, Uuid::nil(), Some("New"), None).await,
        Err(AccountError::NotFound)
    ));
}

async fn denied(pool: &PgPool, actor: &Session, user: Uuid) {
    assert!(matches!(
        update_user(pool, actor, user, Some("Renamed"), None).await,
        Err(AccountError::Forbidden)
    ));
    assert!(matches!(
        update_user(pool, actor, user, None, Some(&Configuration::default())).await,
        Err(AccountError::Forbidden)
    ));
    assert!(matches!(
        delete_user(pool, actor, user).await,
        Err(AccountError::Forbidden)
    ));
}

// #102. Jellyfin 12.4.0 accepted a regular user's POST /Users?userId=<self>
// with a new Name (204, confirmed by GET), but denied another target (403).
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn regular_users_can_only_rename_their_own_account(pool: PgPool) {
    let admin = owner(&pool).await;
    let user = create_user(&pool, admin.user_id, "Alex", PASSWORD.into())
        .await
        .unwrap();
    let viewer = login(&pool, "Alex").await;
    update_user(&pool, &viewer, user, Some("Robin"), None)
        .await
        .unwrap();
    let profile = sessions::profile(&pool, &viewer).await.unwrap();
    assert_eq!(profile.username, "Robin");
    assert_eq!(profile.role, Role::User);
    denied(&pool, &viewer, admin.user_id).await;
    assert!(matches!(
        delete_user(&pool, &viewer, user).await,
        Err(AccountError::Forbidden)
    ));

    sessions::revoke(&pool, admin.user_id, viewer.id)
        .await
        .unwrap();
    denied(&pool, &viewer, user).await;
}

// #102. Jellyfin 12.4.0 UserConfiguration: "smart" becomes "Smart" and
// view IDs use 32 lowercase hexadecimal digits when read back.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn configuration_normalizes_client_values_for_readback(pool: PgPool) -> sqlx::Result<()> {
    let Json(settings): Json<Configuration> = sqlx::query_scalar(
        r#"SELECT '{"SubtitleMode":"smart",
                    "orderedViews":["11223344-5566-7788-99AA-BBCCDDEEFF00"],
                    "subtitleLanguagePreference":null}'::jsonb"#,
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(settings.subtitle_mode, SubtitleMode::Smart);
    assert_eq!(settings.subtitle_language_preference, None);
    let canonical: bool = sqlx::query_scalar(
        r#"SELECT $1::jsonb @> '{"SubtitleMode":"Smart",
                    "OrderedViews":["112233445566778899aabbccddeeff00"],
                    "SubtitleLanguagePreference":null}'::jsonb
            AND NOT ($1::jsonb ?| ARRAY['CastReceiverId', 'AudioLanguagePreference'])"#,
    )
    .bind(Json(settings))
    .fetch_one(&pool)
    .await?;
    assert!(canonical);
    Ok(())
}

// #102. Jellyfin 12.4.0 UserConfiguration, POST /Users/Configuration:
// a replacement resets every omitted setting, including language defaults.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn configuration_replaces_previous_values_even_before_first_login(
    pool: PgPool,
) -> sqlx::Result<()> {
    let migrations = sqlx::migrate!();
    migrations.run_to(50, &pool).await?;
    let owner = setup_admin(&pool, "Owner", PASSWORD.into()).await.unwrap();
    let login = legacy_login::insert(&pool, owner, "tv", "Den").await;
    let user = create_pending_user(&pool, owner, "Alex").await.unwrap();
    migrations.run(&pool).await?;
    let admin = login.assert_upgraded(&pool, &[]).await;
    let pending = || async {
        sessions::directory(&pool, &admin, Some(user), None)
            .await
            .unwrap()
            .pop()
            .unwrap()
            .configuration
    };
    let defaults = pending().await;
    assert!(defaults.play_default_audio_track && defaults.hide_played_in_latest);
    assert!(defaults.remember_audio_selections && defaults.remember_subtitle_selections);
    assert!(defaults.enable_next_episode_auto_play);
    assert_eq!(defaults.subtitle_language_preference.as_deref(), Some(""));
    assert_eq!(defaults.audio_language_preference, None);
    assert_eq!(defaults.subtitle_mode, SubtitleMode::Default);

    let first = Configuration {
        subtitle_language_preference: None,
        audio_language_preference: Some("deu".into()),
        play_default_audio_track: false,
        ordered_views: vec![Uuid::from_u128(42)],
        ..Configuration::default()
    };
    update_user(&pool, &admin, user, None, Some(&first))
        .await
        .unwrap();
    assert_eq!(pending().await, first);
    let Json(second): Json<Configuration> =
        sqlx::query_scalar(r#"SELECT '{"displayMissingEpisodes":true}'::jsonb"#)
            .fetch_one(&pool)
            .await?;
    update_user(&pool, &admin, user, None, Some(&second))
        .await
        .unwrap();
    assert_eq!(
        pending().await,
        Configuration {
            display_missing_episodes: true,
            ..defaults.clone()
        }
    );
    assert_eq!(
        sessions::profile(&pool, &admin)
            .await
            .unwrap()
            .configuration,
        defaults
    );
    Ok(())
}

// #102. Jellyfin 12.4.0 POST /Users accepts a complete UserDto.
// Name and Configuration must become visible together.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn duplicate_name_rolls_back_configuration_alongside_the_name(pool: PgPool) {
    let admin = owner(&pool).await;
    let user = create_user(&pool, admin.user_id, "Alex", PASSWORD.into())
        .await
        .unwrap();
    let viewer = login(&pool, "Alex").await;
    let prefs = Configuration {
        subtitle_mode: SubtitleMode::Always,
        ..Configuration::default()
    };
    update_user(&pool, &viewer, user, Some("Robin"), Some(&prefs))
        .await
        .unwrap();
    let replacement = Configuration::default();
    assert!(matches!(
        update_user(&pool, &viewer, user, Some("OWNER"), Some(&replacement)).await,
        Err(AccountError::Duplicate)
    ));
    let profile = sessions::profile(&pool, &viewer).await.unwrap();
    assert_eq!(profile.username, "Robin");
    assert_eq!(profile.configuration, prefs);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_settings_do_not_rename_the_account(pool: PgPool) {
    let admin = owner(&pool).await;
    assert!(matches!(
        update_user(&pool, &admin, admin.user_id, None, None).await,
        Err(AccountError::Invalid)
    ));
    for invalid in [
        Configuration {
            enable_local_password: true,
            ..Configuration::default()
        },
        Configuration {
            audio_language_preference: Some("de\0".into()),
            ..Configuration::default()
        },
        Configuration {
            subtitle_language_preference: Some("en\n".into()),
            ..Configuration::default()
        },
        Configuration {
            cast_receiver_id: Some("a".repeat(257)),
            ..Configuration::default()
        },
        Configuration {
            grouped_folders: vec![Uuid::nil(); 257],
            ..Configuration::default()
        },
    ] {
        assert!(matches!(
            update_user(&pool, &admin, admin.user_id, Some("Robin"), Some(&invalid)).await,
            Err(AccountError::Invalid)
        ));
    }
    let profile = sessions::profile(&pool, &admin).await.unwrap();
    assert_eq!(profile.username, "Owner");
    assert_eq!(profile.configuration, Configuration::default());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn mutations_recheck_the_api_session_and_current_admin_role(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut admin = owner(&pool).await;
    let target = create_pending_user(&pool, admin.user_id, "Alex")
        .await
        .unwrap();
    let browser = sessions::authenticate_admin(&pool, "Owner", PASSWORD.into(), Uuid::nil())
        .await
        .unwrap();
    denied(&pool, &browser.session, target).await;
    let device = admin.device_id;
    admin.device_id = browser.session.device_id;
    denied(&pool, &admin, target).await;
    admin.device_id = device;
    for change in [
        "UPDATE users SET role='user' WHERE username='Owner'",
        "UPDATE users SET role='admin', enabled=false WHERE username='Owner'",
        "UPDATE users SET enabled=true WHERE username='Owner'; UPDATE sessions SET revoked_at=now()",
        "UPDATE sessions SET revoked_at=NULL, created_at=now()-interval '1 day', expires_at=now()",
    ] {
        sqlx::raw_sql(change).execute(&pool).await?;
        denied(&pool, &admin, target).await;
    }
    denied(&pool, &admin, Uuid::nil()).await;
    let name: String = sqlx::query_scalar("SELECT username FROM users WHERE id=$1")
        .bind(target)
        .fetch_one(&pool)
        .await?;
    assert_eq!(name, "Alex");
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn deleting_the_owner_removes_only_their_data_and_keeps_setup_closed(
    pool: PgPool,
) -> sqlx::Result<()> {
    let first = owner(&pool).await;
    let second = second_admin(&pool, &first).await;
    startup::finish(&pool, Some(first.user_id)).await.unwrap();
    for user in [first.user_id, second.user_id] {
        let settings = Configuration {
            subtitle_mode: SubtitleMode::Smart,
            ..Configuration::default()
        };
        update_user(&pool, &second, user, None, Some(&settings))
            .await
            .unwrap();
    }
    sqlx::raw_sql(
        "INSERT INTO libraries(name,kind) VALUES ('Films','movies');
         INSERT INTO items(library_id,kind,name) SELECT id,'movie','Film' FROM libraries;
         INSERT INTO library_grants(user_id,library_id)
             SELECT u.id,l.id FROM users u CROSS JOIN libraries l;
         INSERT INTO user_item_data(user_id,item_id,play_count)
             SELECT u.id,i.id,3 FROM users u CROSS JOIN items i;
         INSERT INTO playback_sessions(user_id,session_id,item_id)
             SELECT s.user_id,s.id,i.id FROM sessions s CROSS JOIN items i;",
    )
    .execute(&pool)
    .await?;

    assert!(matches!(
        delete_user(&pool, &second, second.user_id).await,
        Err(AccountError::Forbidden)
    ));
    delete_user(&pool, &second, first.user_id).await.unwrap();
    assert!(matches!(
        delete_user(&pool, &second, first.user_id).await,
        Err(AccountError::NotFound)
    ));
    let settings = startup::settings(&pool).await.unwrap();
    assert!(settings.configured && settings.wizard_finished);
    assert_eq!(settings.owner_name, None);
    assert!(matches!(
        sessions::profile(&pool, &first).await,
        Err(SessionError::Unauthorized)
    ));
    assert_eq!(
        sessions::profile(&pool, &second).await.unwrap().role,
        Role::Admin
    );
    for query in [
        "SELECT id FROM users",
        "SELECT user_id FROM credentials",
        "SELECT user_id FROM devices",
        "SELECT user_id FROM sessions",
        "SELECT user_id FROM library_grants",
        "SELECT user_id FROM user_configuration",
        "SELECT user_id FROM user_item_data",
        "SELECT user_id FROM playback_sessions",
    ] {
        let remaining: Vec<Uuid> = sqlx::query_scalar(query).fetch_all(&pool).await?;
        assert_eq!(remaining, [second.user_id], "{query}");
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn concurrent_cross_deletes_leave_one_active_administrator(pool: PgPool) {
    let first = owner(&pool).await;
    let second = second_admin(&pool, &first).await;
    let results = tokio::join!(
        delete_user(&pool, &first, second.user_id),
        delete_user(&pool, &second, first.user_id),
    );
    let remaining = match results {
        (Ok(()), Err(AccountError::Forbidden)) => first,
        (Err(AccountError::Forbidden), Ok(())) => second,
        other => panic!("expected exactly one authorized deletion, got {other:?}"),
    };
    let users = sessions::directory(&pool, &remaining, None, None)
        .await
        .unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].role, Role::Admin);
    assert!(matches!(
        delete_user(&pool, &remaining, remaining.user_id).await,
        Err(AccountError::Forbidden)
    ));
}
