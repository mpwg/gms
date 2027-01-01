// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{
        AccountError, Role, can_read, create_pending_user, create_user, grants, set_grant,
        set_role, setup_admin,
    },
    activation,
    sessions::{self, Device, SessionError},
};
use sqlx::PgPool;
use uuid::Uuid;

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn setup_only_succeeds_once_across_restarts(pool: PgPool) {
    let server = gms_store::initialize(&pool).await.unwrap();
    let owner = setup_admin(&pool, "Robin", "first password".into())
        .await
        .unwrap();
    assert_eq!(gms_store::initialize(&pool).await.unwrap(), server);
    let other = setup_admin(&pool, "Alex", "new password".into()).await;
    assert!(matches!(other, Err(AccountError::AlreadyConfigured)));
    let saved: Vec<(Uuid, String, String, bool, String)> = sqlx::query_as(
        "SELECT id, username, role, enabled, password_hash
         FROM users JOIN credentials ON user_id = id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(saved.len(), 1);
    let (id, name, role, enabled, hash) = &saved[0];
    assert_eq!(*id, owner);
    assert_eq!(name, "Robin");
    assert_eq!(role, "admin");
    assert!(enabled);
    assert!(hash.starts_with("$argon2id$"));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_one_concurrent_setup_can_create_a_user(pool: PgPool) {
    let (a, b) = tokio::join!(
        setup_admin(&pool, "Robin", "first password".into()),
        setup_admin(&pool, "Alex", "new password".into()),
    );
    let winner = match (a, b) {
        (Ok(id), Err(AccountError::AlreadyConfigured))
        | (Err(AccountError::AlreadyConfigured), Ok(id)) => id,
        other => panic!("expected exactly one successful setup, got {other:?}"),
    };
    let users: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(users, [winner]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_failed_setup_can_be_retried(pool: PgPool) {
    assert!(setup_admin(&pool, "  ", "a password".into()).await.is_err());
    assert!(
        setup_admin(&pool, "Robin", "a password".into())
            .await
            .is_ok()
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_name_collision_rolls_back_the_setup_claim(pool: PgPool) {
    sqlx::query("INSERT INTO users(username) VALUES ('Robin')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        setup_admin(&pool, "ROBIN", "password".into()).await,
        Err(AccountError::Duplicate)
    ));
    let owner = setup_admin(&pool, "Alex", "password".into()).await.unwrap();
    assert!(matches!(
        set_role(&pool, owner, owner, Role::User).await,
        Err(AccountError::Forbidden)
    ));
}

async fn library(pool: &PgPool, kind: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ($1,$1) RETURNING id")
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap()
}

// #45 and #102. A pending account can receive an activation link, but it
// has neither a credential nor any library access at creation time.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn pending_user_can_log_in_only_after_activation_and_starts_without_grants(pool: PgPool) {
    let admin = setup_admin(&pool, "Robin", "first password".into())
        .await
        .unwrap();
    let movies = library(&pool, "movies").await;
    let user = create_pending_user(&pool, admin, "  Alex  ").await.unwrap();
    let stored: (String, Role, bool, bool) = sqlx::query_as(
        "SELECT username, role, enabled, EXISTS(SELECT FROM credentials WHERE user_id=u.id)
         FROM users u WHERE id=$1",
    )
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, ("Alex".into(), Role::User, true, false));
    assert!(grants(&pool, user).await.unwrap().is_empty());
    assert!(!can_read(&pool, user, movies).await.unwrap());

    let token = activation::issue(&pool, admin, user).await.unwrap();
    let login = |password: &str| {
        sessions::authenticate(
            &pool,
            "alex",
            password.into(),
            Device {
                id: "tablet",
                name: "Screen",
            },
        )
    };
    for password in ["", "chosen"] {
        assert!(matches!(
            login(password).await,
            Err(SessionError::Unauthorized)
        ));
    }
    activation::redeem(&pool, &token, "chosen".into())
        .await
        .unwrap();
    let session = login("chosen").await.unwrap().session;
    assert_eq!(session.user_id, user);
    assert_eq!(session.role, Role::User);
    assert!(!can_read(&pool, user, movies).await.unwrap());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn pending_names_follow_the_same_rules_without_relaxing_password_creation(pool: PgPool) {
    let admin = setup_admin(&pool, "Robin", "first password".into())
        .await
        .unwrap();
    assert!(matches!(
        create_pending_user(&pool, admin, " ROBIN ").await,
        Err(AccountError::Duplicate)
    ));
    for name in ["  ", "null\0byte", &"ä".repeat(129)] {
        assert!(matches!(
            create_pending_user(&pool, admin, name).await,
            Err(AccountError::Invalid)
        ));
    }
    assert!(matches!(
        create_user(&pool, admin, "Straße", String::new()).await,
        Err(AccountError::Invalid)
    ));
    create_pending_user(&pool, admin, "Straße").await.unwrap();
    assert!(matches!(
        create_pending_user(&pool, admin, "STRASSE").await,
        Err(AccountError::Duplicate)
    ));
    assert!(matches!(
        create_user(&pool, admin, " STRASSE ", "chosen".into()).await,
        Err(AccountError::Duplicate)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn grants_are_per_account_and_per_library(pool: PgPool) {
    let admin = setup_admin(&pool, "Alex", "first password".into())
        .await
        .unwrap();
    let robin = create_user(&pool, admin, "Robin", "password A".into())
        .await
        .unwrap();
    let taylor = create_user(&pool, admin, "Taylor", "password B".into())
        .await
        .unwrap();
    let films = library(&pool, "movies").await;
    let shows = library(&pool, "shows").await;
    for user in [robin, taylor] {
        assert!(!can_read(&pool, user, films).await.unwrap());
    }
    set_grant(&pool, admin, robin, films, true).await.unwrap();
    assert!(can_read(&pool, robin, films).await.unwrap());
    assert!(!can_read(&pool, taylor, films).await.unwrap());
    for user in [robin, taylor] {
        assert!(!can_read(&pool, user, shows).await.unwrap());
    }
    set_grant(&pool, admin, robin, films, false).await.unwrap();
    assert!(!can_read(&pool, robin, films).await.unwrap());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn users_cannot_promote_themselves_or_grant_access(pool: PgPool) {
    let admin = setup_admin(&pool, "Alex", "first password".into())
        .await
        .unwrap();
    let user = create_user(&pool, admin, "Robin", "password".into())
        .await
        .unwrap();
    let films = library(&pool, "movies").await;
    let shows = library(&pool, "shows").await;
    set_grant(&pool, admin, user, films, true).await.unwrap();
    assert!(matches!(
        set_role(&pool, user, user, Role::Admin).await,
        Err(AccountError::Forbidden)
    ));
    assert!(matches!(
        set_grant(&pool, user, user, shows, true).await,
        Err(AccountError::Forbidden)
    ));
    assert!(matches!(
        create_user(&pool, user, "Sam", "pw".into()).await,
        Err(AccountError::Forbidden)
    ));
    assert!(matches!(
        create_pending_user(&pool, user, "Sam").await,
        Err(AccountError::Forbidden)
    ));
    create_pending_user(&pool, admin, "Sam").await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT role FROM users WHERE id=$1")
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap(),
        "user"
    );
    assert!(can_read(&pool, user, films).await.unwrap());
    assert!(!can_read(&pool, user, shows).await.unwrap());
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(admin)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        create_pending_user(&pool, admin, "Taylor").await,
        Err(AccountError::Forbidden)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn readable_libraries_match_per_item_checks_and_exclude_disabled_users(pool: PgPool) {
    let admin = setup_admin(&pool, "Robin", "fixture".into()).await.unwrap();
    let user = create_user(&pool, admin, "Lee", "fixture".into())
        .await
        .unwrap();
    let movies = library(&pool, "movies").await;
    let shows = library(&pool, "shows").await;
    set_grant(&pool, admin, user, movies, true).await.unwrap();
    for actor in [admin, user, Uuid::new_v4()] {
        let ids = sqlx::query_scalar::<_, Uuid>("SELECT id FROM gms_readable_libraries($1)")
            .bind(actor)
            .fetch_all(&pool)
            .await
            .unwrap();
        for lib in [movies, shows] {
            assert_eq!(
                ids.contains(&lib),
                can_read(&pool, actor, lib).await.unwrap()
            );
        }
    }
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    assert!(!can_read(&pool, user, movies).await.unwrap());
}
