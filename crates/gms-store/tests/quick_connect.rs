// SPDX-License-Identifier: AGPL-3.0-or-later

//! #47. Jellyfin OpenAPI 12.4.0 QuickConnectResult and the observed renewal
//! of DateAdded on approval. GMS binds an exchange to one requesting client
//! and one still-active login. Successful exchange removes the challenge.

use gms_store::{
    accounts::{self, Role},
    quick_connect::{Client, QuickError, authorize, exchange, initiate, state},
    sessions::{self, Device, Login},
};
use sqlx::PgPool;

fn client(id: &str) -> Client<'_> {
    Client {
        app_name: "Player",
        app_version: "1.0",
        device: Device {
            id,
            name: "Television",
        },
    }
}

async fn login(pool: &PgPool, name: &str) -> Login {
    sessions::authenticate(
        pool,
        name,
        "fixture".into(),
        Device {
            id: "phone",
            name: "Screen",
        },
    )
    .await
    .unwrap()
}

async fn approver(pool: &PgPool) -> Login {
    accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    login(pool, "Robin").await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t1_polling_returns_the_challenge_but_cannot_sign_in_before_approval(pool: PgPool) {
    let c = initiate(&pool, client("tv")).await.unwrap();
    assert_eq!(c.code.len(), 6);
    assert!(c.code.bytes().all(|b| b.is_ascii_digit()));
    assert_eq!(c.secret.len(), 64);
    assert!(c.secret.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(c.date_added.ends_with('Z'));
    assert!(!c.authenticated);
    let poll = state(&pool, &c.secret).await.unwrap();
    assert!(poll.secret == c.secret && poll.code == c.code);
    assert_eq!(poll.app_name, "Player");
    assert_eq!(poll.app_version, "1.0");
    assert_eq!(poll.device_id, "tv");
    assert_eq!(poll.device_name, "Television");
    assert_eq!(poll.date_added, c.date_added);
    assert!(!poll.authenticated);
    assert!(matches!(
        exchange(&pool, &c.secret, client("tv")).await,
        Err(QuickError::NotFound)
    ));
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sessions, 0);
    let (digest, ttl): (Vec<u8>, bool) = sqlx::query_as(
        "SELECT secret_digest, expires_at - date_added = interval '5 minutes' FROM quick_connect",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(digest == gms_auth::token_digest(&c.secret));
    assert!(ttl);
    let owner = approver(&pool).await;
    authorize(&pool, &owner.session, &c.code).await.unwrap();
    let approved = state(&pool, &c.secret).await.unwrap();
    assert!(approved.authenticated);
    assert!(approved.secret == c.secret && approved.code == c.code);
    assert!(approved.date_added > c.date_added);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t2_only_the_approved_client_can_exchange_once_even_during_a_race(pool: PgPool) {
    let owner = approver(&pool).await;
    let a = initiate(&pool, client("left")).await.unwrap();
    let b = initiate(&pool, client("right")).await.unwrap();
    assert!(a.code != b.code && a.secret != b.secret);
    authorize(&pool, &owner.session, &a.code).await.unwrap();
    assert!(!state(&pool, &b.secret).await.unwrap().authenticated);
    assert!(matches!(
        exchange(&pool, &b.secret, client("right")).await,
        Err(QuickError::NotFound)
    ));
    for wrong_client in [
        client("right"),
        Client {
            app_name: "Other",
            ..client("left")
        },
        Client {
            app_version: "2.0",
            ..client("left")
        },
        Client {
            device: Device {
                id: "left",
                name: "Other",
            },
            ..client("left")
        },
    ] {
        assert!(matches!(
            exchange(&pool, &a.secret, wrong_client).await,
            Err(QuickError::NotFound)
        ));
    }
    let results = tokio::join!(
        exchange(&pool, &a.secret, client("left")),
        exchange(&pool, &a.secret, client("left")),
    );
    let login = match results {
        (Ok(login), Err(QuickError::NotFound)) | (Err(QuickError::NotFound), Ok(login)) => login,
        _ => panic!("expected exactly one exchange"),
    };
    assert_eq!(login.session.user_id, owner.session.user_id);
    assert_eq!(login.session.external_id, "left");
    let verified = sessions::resolve(&pool, &login.token, Some("left"))
        .await
        .unwrap();
    assert_eq!(verified.id, login.session.id);
    assert!(matches!(
        state(&pool, &a.secret).await,
        Err(QuickError::NotFound)
    ));
    let issued: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE user_id=$1")
        .bind(owner.session.user_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(issued, 2);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t3_an_approval_cannot_be_forged_or_reassigned_by_another_user(pool: PgPool) {
    let owner = approver(&pool).await;
    let viewer_id = accounts::create_user(&pool, owner.session.user_id, "Alex", "fixture".into())
        .await
        .unwrap();
    let mut viewer = login(&pool, "Alex").await;
    let c = initiate(&pool, client("tv")).await.unwrap();
    viewer.session.user_id = owner.session.user_id;
    assert!(matches!(
        authorize(&pool, &viewer.session, &c.code).await,
        Err(QuickError::Forbidden)
    ));
    viewer.session.user_id = viewer_id;
    authorize(&pool, &viewer.session, &c.code).await.unwrap();
    assert!(authorize(&pool, &owner.session, &c.code).await.is_err());
    let new = exchange(&pool, &c.secret, client("tv")).await.unwrap();
    assert_eq!(new.session.user_id, viewer_id);
    assert_eq!(new.session.role, Role::User);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn racing_approvals_bind_the_login_to_the_winning_account(pool: PgPool) {
    let owner = approver(&pool).await;
    accounts::create_user(&pool, owner.session.user_id, "Alex", "fixture".into())
        .await
        .unwrap();
    let viewer = login(&pool, "Alex").await;
    let c = initiate(&pool, client("tv")).await.unwrap();
    let pair = tokio::join!(
        authorize(&pool, &owner.session, &c.code),
        authorize(&pool, &viewer.session, &c.code),
    );
    let winner = match pair {
        (Ok(()), Err(QuickError::NotFound)) => owner.session.user_id,
        (Err(QuickError::NotFound), Ok(())) => viewer.session.user_id,
        other => panic!("expected exactly one approval, got {other:?}"),
    };
    let login = exchange(&pool, &c.secret, client("tv")).await.unwrap();
    assert_eq!(login.session.user_id, winner);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn failed_session_insert_does_not_consume_the_approval(pool: PgPool) {
    let owner = approver(&pool).await;
    let c = initiate(&pool, client("tv")).await.unwrap();
    authorize(&pool, &owner.session, &c.code).await.unwrap();
    sqlx::query("ALTER TABLE sessions ADD CONSTRAINT fixture_failure CHECK (false) NOT VALID")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        exchange(&pool, &c.secret, client("tv")).await,
        Err(QuickError::Unavailable)
    ));
    sqlx::query("ALTER TABLE sessions DROP CONSTRAINT fixture_failure")
        .execute(&pool)
        .await
        .unwrap();
    assert!(state(&pool, &c.secret).await.unwrap().authenticated);
    let new = exchange(&pool, &c.secret, client("tv")).await.unwrap();
    assert_eq!(new.session.user_id, owner.session.user_id);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn expired_revoked_and_disabled_approvers_cannot_create_another_session(pool: PgPool) {
    let owner = approver(&pool).await;
    let c = initiate(&pool, client("tv")).await.unwrap();
    authorize(&pool, &owner.session, &c.code).await.unwrap();
    sessions::logout(&pool, &owner.token, None).await.unwrap();
    assert!(matches!(
        exchange(&pool, &c.secret, client("tv")).await,
        Err(QuickError::Forbidden)
    ));
    assert!(matches!(
        state(&pool, &c.secret).await,
        Err(QuickError::NotFound)
    ));
    let c = initiate(&pool, client("tv")).await.unwrap();
    assert!(matches!(
        authorize(&pool, &owner.session, &c.code).await,
        Err(QuickError::Forbidden)
    ));
    let current = login(&pool, "Robin").await;
    authorize(&pool, &current.session, &c.code).await.unwrap();
    sqlx::query("UPDATE sessions SET created_at=now()-interval '2 days', expires_at=now()-interval '1 day' WHERE id=$1")
        .bind(current.session.id).execute(&pool).await.unwrap();
    assert!(matches!(
        exchange(&pool, &c.secret, client("tv")).await,
        Err(QuickError::Forbidden)
    ));
    let active = login(&pool, "Robin").await;
    let c = initiate(&pool, client("tv")).await.unwrap();
    authorize(&pool, &active.session, &c.code).await.unwrap();
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(active.session.user_id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        exchange(&pool, &c.secret, client("tv")).await,
        Err(QuickError::Forbidden)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn expiration_closes_both_pending_and_approved_challenges_and_frees_capacity(pool: PgPool) {
    let owner = approver(&pool).await;
    let pending = initiate(&pool, client("tv")).await.unwrap();
    let approved = initiate(&pool, client("desktop")).await.unwrap();
    authorize(&pool, &owner.session, &approved.code)
        .await
        .unwrap();
    sqlx::query("UPDATE quick_connect SET expires_at=clock_timestamp()")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        state(&pool, &pending.secret).await,
        Err(QuickError::NotFound)
    ));
    assert!(matches!(
        authorize(&pool, &owner.session, &pending.code).await,
        Err(QuickError::NotFound)
    ));
    assert!(matches!(
        exchange(&pool, &approved.secret, client("desktop")).await,
        Err(QuickError::NotFound)
    ));
    initiate(&pool, client("next")).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM quick_connect")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn the_last_free_slot_cannot_be_issued_twice(pool: PgPool) {
    sqlx::query(
        "INSERT INTO quick_connect(secret_digest, code, app_name, app_version, device_id, device_name)
         SELECT decode(lpad(to_hex(n),64,'0'), 'hex'), lpad(n::text,6,'0'), 'App','1',n::text,'Screen'
         FROM generate_series(1,255) n",
    ).execute(&pool).await.unwrap();
    let pair = tokio::join!(initiate(&pool, client("a")), initiate(&pool, client("b")));
    assert!(matches!(
        pair,
        (Ok(_), Err(QuickError::Limited)) | (Err(QuickError::Limited), Ok(_))
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn five_failed_confirmations_limit_only_that_account_for_one_minute(pool: PgPool) {
    let owner = approver(&pool).await;
    accounts::create_user(&pool, owner.session.user_id, "Alex", "fixture".into())
        .await
        .unwrap();
    let viewer = login(&pool, "Alex").await;
    let c = initiate(&pool, client("tv")).await.unwrap();
    let incorrect = if c.code == "000000" {
        "111111"
    } else {
        "000000"
    };
    for _ in 0..5 {
        assert!(matches!(
            authorize(&pool, &owner.session, incorrect).await,
            Err(QuickError::NotFound)
        ));
    }
    let renewed = login(&pool, "Robin").await;
    assert!(matches!(
        authorize(&pool, &renewed.session, &c.code).await,
        Err(QuickError::Limited)
    ));
    authorize(&pool, &viewer.session, &c.code).await.unwrap();
    sqlx::query(
        "UPDATE quick_connect_failures SET failed_at=clock_timestamp()-interval '1 minute'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let next = initiate(&pool, client("desktop")).await.unwrap();
    authorize(&pool, &renewed.session, &next.code)
        .await
        .unwrap();
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_client_fields_are_rejected_before_creation(pool: PgPool) {
    for client in [
        client("  "),
        client("tv\0hidden"),
        Client {
            app_name: "",
            ..client("tv")
        },
        Client {
            app_version: "1\n2",
            ..client("tv")
        },
        Client {
            device: Device { id: "tv", name: "" },
            ..client("tv")
        },
    ] {
        assert!(matches!(
            initiate(&pool, client).await,
            Err(QuickError::Invalid)
        ));
    }
}
