// SPDX-License-Identifier: AGPL-3.0-or-later

//! #45. Local activation rules for an imported account without credentials.

use gms_store::{
    activation::{ActivationError, assign, issue, redeem},
    sessions::{self, Device, Login, SessionError},
};
use sqlx::PgPool;
use uuid::Uuid;

async fn accounts(pool: &PgPool) -> (Uuid, Uuid) {
    let admin = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ('Robin','admin',true) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let imported =
        sqlx::query_scalar("INSERT INTO users(username,enabled) VALUES ('Alex',true) RETURNING id")
            .fetch_one(pool)
            .await
            .unwrap();
    (admin, imported)
}

async fn login(pool: &PgPool, password: &str) -> Result<Login, SessionError> {
    sessions::authenticate(
        pool,
        "Alex",
        password.into(),
        Device {
            id: "tablet",
            name: "Screen",
        },
    )
    .await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_an_enabled_admin_can_issue_a_short_lived_token_stored_as_a_digest(pool: PgPool) {
    let (admin, user) = accounts(&pool).await;
    assert!(matches!(
        issue(&pool, user, user).await,
        Err(ActivationError::Forbidden)
    ));
    assert!(matches!(
        issue(&pool, admin, Uuid::nil()).await,
        Err(ActivationError::NotFound)
    ));
    let before: String = sqlx::query_scalar("SELECT clock_timestamp()::text")
        .fetch_one(&pool)
        .await
        .unwrap();
    let token = issue(&pool, admin, user).await.unwrap();
    let (digest, ttl): (Vec<u8>, bool) = sqlx::query_as(
        "SELECT token_digest,
                expires_at - interval '30 minutes' BETWEEN $2::text::timestamptz AND clock_timestamp()
         FROM activation_tokens WHERE user_id = $1",
    )
    .bind(user)
    .bind(before)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(ttl);
    assert!(digest == gms_auth::token_digest(&token));
    assert!(matches!(
        login(&pool, &token).await,
        Err(SessionError::Unauthorized)
    ));
}

// T1. Link and QR represent the same grant, even when submitted concurrently.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn simultaneous_link_and_qr_submissions_accept_exactly_one_password(pool: PgPool) {
    let (admin, user) = accounts(&pool).await;
    let token = issue(&pool, admin, user).await.unwrap();
    let (link, qr) = tokio::join!(
        redeem(&pool, &token, "from link".into()),
        redeem(&pool, &token, "from QR".into()),
    );
    let (winner, loser) = match (link, qr) {
        (Ok(()), Err(ActivationError::Invalid)) => ("from link", "from QR"),
        (Err(ActivationError::Invalid), Ok(())) => ("from QR", "from link"),
        other => panic!("expected one accepted password, got {other:?}"),
    };
    assert!(matches!(
        redeem(&pool, &token, "retry".into()).await,
        Err(ActivationError::Invalid)
    ));
    assert!(matches!(
        login(&pool, loser).await,
        Err(SessionError::Unauthorized)
    ));
    assert_eq!(login(&pool, winner).await.unwrap().session.user_id, user);
}

// T2. Neither a replaced QR nor an expired replacement can set a password.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reissue_replaces_the_old_token_and_expiration_prevents_redemption(pool: PgPool) {
    let (admin, user) = accounts(&pool).await;
    let old = issue(&pool, admin, user).await.unwrap();
    let current = issue(&pool, admin, user).await.unwrap();
    assert!(old != current);
    assert!(matches!(
        redeem(&pool, &old, "old".into()).await,
        Err(ActivationError::Invalid)
    ));
    let result =
        sqlx::query("UPDATE activation_tokens SET expires_at=clock_timestamp() WHERE user_id=$1")
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
    assert_eq!(result.rows_affected(), 1);
    assert!(matches!(
        redeem(&pool, &current, "expired".into()).await,
        Err(ActivationError::Invalid)
    ));
    let has_password: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM credentials WHERE user_id=$1)")
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!has_password);
}

// T3. Direct password assignment supersedes all outstanding activation links.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn admin_assignment_invalidates_the_link_and_revokes_old_logins(pool: PgPool) {
    let (admin, user) = accounts(&pool).await;
    let token = issue(&pool, admin, user).await.unwrap();
    assert!(matches!(
        assign(&pool, user, user, "not admin".into()).await,
        Err(ActivationError::Forbidden)
    ));
    assign(&pool, admin, user, "first".into()).await.unwrap();
    assert!(matches!(
        redeem(&pool, &token, "from link".into()).await,
        Err(ActivationError::Invalid)
    ));
    let first = login(&pool, "first").await.unwrap();
    assign(&pool, admin, user, "replacement".into())
        .await
        .unwrap();
    assert!(matches!(
        sessions::resolve(&pool, &first.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(matches!(
        login(&pool, "first").await,
        Err(SessionError::Unauthorized)
    ));
    assert_eq!(
        login(&pool, "replacement").await.unwrap().session.user_id,
        user
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn disabled_accounts_cannot_issue_receive_or_redeem_activation_links(pool: PgPool) {
    let (admin, user) = accounts(&pool).await;
    let token = issue(&pool, admin, user).await.unwrap();
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        issue(&pool, admin, user).await,
        Err(ActivationError::NotFound)
    ));
    assert!(matches!(
        assign(&pool, admin, user, "blocked".into()).await,
        Err(ActivationError::NotFound)
    ));
    assert!(matches!(
        redeem(&pool, &token, "blocked".into()).await,
        Err(ActivationError::Invalid)
    ));
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(admin)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        issue(&pool, admin, user).await,
        Err(ActivationError::Forbidden)
    ));
    assert!(matches!(
        assign(&pool, admin, user, "blocked".into()).await,
        Err(ActivationError::Forbidden)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn re_enabling_an_account_does_not_restore_an_earlier_link(pool: PgPool) {
    let (admin, user) = accounts(&pool).await;
    let token = issue(&pool, admin, user).await.unwrap();
    for enabled in [false, true] {
        gms_store::policy::update(
            &pool,
            admin,
            user,
            gms_store::policy::Update {
                enabled: Some(enabled),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    assert!(matches!(
        redeem(&pool, &token, "old".into()).await,
        Err(ActivationError::Invalid)
    ));
    let replacement = issue(&pool, admin, user).await.unwrap();
    redeem(&pool, &replacement, "new".into()).await.unwrap();
    assert_eq!(login(&pool, "new").await.unwrap().session.user_id, user);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_input_preserves_the_link_and_password_until_success(pool: PgPool) {
    let (admin, user) = accounts(&pool).await;
    assign(&pool, admin, user, "existing".into()).await.unwrap();
    let first = login(&pool, "existing").await.unwrap();
    let token = issue(&pool, admin, user).await.unwrap();
    assert!(matches!(
        assign(&pool, admin, user, String::new()).await,
        Err(ActivationError::Invalid)
    ));
    assert!(matches!(
        redeem(&pool, &token, String::new()).await,
        Err(ActivationError::Invalid)
    ));
    for wrong in ["", "invalid", &first.token] {
        assert!(matches!(
            redeem(&pool, wrong, "wrong".into()).await,
            Err(ActivationError::Invalid)
        ));
    }
    assert!(sessions::resolve(&pool, &first.token, None).await.is_ok());
    redeem(&pool, &token, "new".into()).await.unwrap();
    assert!(matches!(
        sessions::resolve(&pool, &first.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    assert_eq!(login(&pool, "new").await.unwrap().session.user_id, user);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn credential_write_failure_rolls_back_token_consumption(pool: PgPool) {
    let (admin, user) = accounts(&pool).await;
    let token = issue(&pool, admin, user).await.unwrap();
    sqlx::query("ALTER TABLE credentials ADD CONSTRAINT fixture_failure CHECK (false)")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        redeem(&pool, &token, "first".into()).await,
        Err(ActivationError::Unavailable)
    ));
    sqlx::query("ALTER TABLE credentials DROP CONSTRAINT fixture_failure")
        .execute(&pool)
        .await
        .unwrap();
    redeem(&pool, &token, "retry".into()).await.unwrap();
    assert_eq!(login(&pool, "retry").await.unwrap().session.user_id, user);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn login_racing_with_password_assignment_cannot_keep_an_old_session(pool: PgPool) {
    let (admin, user) = accounts(&pool).await;
    assign(&pool, admin, user, "before".into()).await.unwrap();
    let (login_result, update) = tokio::join!(
        login(&pool, "before"),
        assign(&pool, admin, user, "after".into()),
    );
    update.unwrap();
    match login_result {
        Ok(old) => assert!(matches!(
            sessions::resolve(&pool, &old.token, None).await,
            Err(SessionError::Unauthorized)
        )),
        Err(SessionError::Unauthorized) => (),
        Err(other) => panic!("unexpected login result: {other:?}"),
    }
    assert_eq!(login(&pool, "after").await.unwrap().session.user_id, user);
}
