// SPDX-License-Identifier: AGPL-3.0-or-later

//! OpenID Connect Core 1.0, errata set 2, §§2 and 5.7. Only the exact
//! issuer and subject pair identifies the same returning user.
//! https://openid.net/specs/openid-connect-core-1_0.html#ClaimStability

use gms_store::{
    accounts::{self, Role},
    oidc::{self, Identity},
    sessions::{self, Device, SessionError},
};
use sqlx::PgPool;
use uuid::Uuid;

const PASSWORD: &str = "example password";
const ISSUER: &str = "https://id.example.test/A";
const X: Identity<'static> = Identity {
    issuer: ISSUER,
    subject: "X",
};
const OTHER_ISSUER: Identity<'static> = Identity {
    issuer: "https://id.example.test/B",
    ..X
};
const DEVICE: Device<'static> = Device {
    id: "tv",
    name: "Screen",
};

async fn setup(pool: &PgPool) -> Uuid {
    accounts::setup_admin(pool, "Alex", PASSWORD.into())
        .await
        .unwrap()
}

#[track_caller]
fn unauthorized<T>(result: Result<T, SessionError>) {
    assert!(matches!(result, Err(SessionError::Unauthorized)));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn database_rejects_malformed_identifiers(pool: PgPool) {
    let owner = setup(&pool).await;
    for (issuer, subject) in [
        ("", "X"),
        (&"a".repeat(2049), "X"),
        (ISSUER, ""),
        (ISSUER, "é"),
        (ISSUER, &"x".repeat(256)),
    ] {
        let err = sqlx::query(
            "INSERT INTO oidc_identities (issuer, subject, user_id) VALUES ($1, $2, $3)",
        )
        .bind(issuer)
        .bind(subject)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap_err();
        assert!(
            err.as_database_error().unwrap().is_check_violation(),
            "{err}"
        );
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn returning_identity_keeps_the_local_account_and_its_grants(pool: PgPool) {
    let owner = setup(&pool).await;
    let user = accounts::create_user(&pool, owner, "Renée", PASSWORD.into())
        .await
        .unwrap();
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name, kind) VALUES ('Cinema', 'movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    accounts::set_grant(&pool, owner, user, library, true)
        .await
        .unwrap();

    let linked = oidc::link(&pool, X, " Renée ", PASSWORD.into())
        .await
        .unwrap();
    assert_eq!(linked, user);
    let records: (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM devices), (SELECT count(*) FROM sessions)")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(records, (0, 0));

    let first = oidc::authenticate(&pool, X, DEVICE).await.unwrap();
    assert_eq!(first.session.user_id, user);
    let second = oidc::authenticate(&pool, X, DEVICE).await.unwrap();
    unauthorized(sessions::resolve(&pool, &first.token, None).await);
    let session = sessions::resolve(&pool, &second.token, Some(DEVICE.id))
        .await
        .unwrap();
    let profile = sessions::profile(&pool, &session).await.unwrap();
    assert_eq!(profile.user_id, user);
    assert_eq!(profile.username, "Renée");
    assert_eq!(profile.role, Role::User);
    assert_eq!(profile.libraries, [library]);
    let local = sessions::authenticate(&pool, "Renée", PASSWORD.into(), DEVICE)
        .await
        .unwrap();
    assert_eq!(local.session.user_id, user);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn both_claims_must_match_exactly_and_unknown_pairs_never_register(pool: PgPool) {
    let owner = setup(&pool).await;
    unauthorized(oidc::authenticate(&pool, X, DEVICE).await);
    unauthorized(oidc::link(&pool, X, "Alex", "wrong".into()).await);
    unauthorized(oidc::authenticate(&pool, X, DEVICE).await);
    assert_eq!(
        oidc::link(&pool, X, "Alex", PASSWORD.into()).await.unwrap(),
        owner
    );
    for other in [
        OTHER_ISSUER,
        Identity {
            issuer: "https://id.example.test/a",
            ..X
        },
        Identity { subject: "Y", ..X },
        Identity { subject: "x", ..X },
        Identity { subject: " X", ..X },
    ] {
        unauthorized(oidc::authenticate(&pool, other, DEVICE).await);
    }
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM users), (SELECT count(*) FROM oidc_identities),
                (SELECT count(*) FROM sessions)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (1, 1, 0));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn linking_is_idempotent_but_cannot_replace_the_subject(pool: PgPool) {
    let owner = setup(&pool).await;
    for _ in 0..2 {
        assert_eq!(
            oidc::link(&pool, X, "Alex", PASSWORD.into()).await.unwrap(),
            owner
        );
    }
    unauthorized(oidc::link(&pool, X, "Alex", "wrong".into()).await);
    let other = Identity { subject: "Y", ..X };
    assert!(matches!(
        oidc::link(&pool, other, "Alex", PASSWORD.into()).await,
        Err(SessionError::Forbidden)
    ));
    unauthorized(oidc::authenticate(&pool, other, DEVICE).await);
    let login = oidc::authenticate(&pool, X, DEVICE).await.unwrap();
    assert_eq!(login.session.user_id, owner);
    unauthorized(sessions::resolve_admin(&pool, &login.token).await);
    assert_eq!(
        oidc::link(&pool, OTHER_ISSUER, "Alex", PASSWORD.into())
            .await
            .unwrap(),
        owner
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_one_local_account_can_claim_the_same_identity(pool: PgPool) {
    let owner = setup(&pool).await;
    let user = accounts::create_user(&pool, owner, "Sam", PASSWORD.into())
        .await
        .unwrap();
    let winner = match tokio::join!(
        oidc::link(&pool, X, "Alex", PASSWORD.into()),
        oidc::link(&pool, X, "Sam", PASSWORD.into())
    ) {
        (Ok(id), Err(SessionError::Forbidden)) if id == owner => owner,
        (Err(SessionError::Forbidden), Ok(id)) if id == user => user,
        result => panic!("expected exactly one successful link, got {result:?}"),
    };
    let login = oidc::authenticate(&pool, X, DEVICE).await.unwrap();
    assert_eq!(login.session.user_id, winner);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn disabled_or_passwordless_accounts_cannot_link_or_sign_in(pool: PgPool) {
    let owner = setup(&pool).await;
    accounts::create_pending_user(&pool, owner, "Sam")
        .await
        .unwrap();
    unauthorized(oidc::link(&pool, X, "Sam", PASSWORD.into()).await);
    oidc::link(&pool, X, "Alex", PASSWORD.into()).await.unwrap();
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        oidc::link(&pool, X, "Alex", PASSWORD.into()).await,
        Err(SessionError::Forbidden)
    ));
    assert!(matches!(
        oidc::authenticate(&pool, X, DEVICE).await,
        Err(SessionError::Forbidden)
    ));
    sqlx::query("UPDATE users SET enabled=true WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM credentials WHERE user_id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    unauthorized(oidc::authenticate(&pool, X, DEVICE).await);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn oidc_rejects_malformed_claims_and_device_information(pool: PgPool) {
    let owner = setup(&pool).await;
    let issuer = format!("{ISSUER}{}", "a".repeat(2048 - ISSUER.len()));
    let subject = "X".repeat(255);
    let max = Identity {
        issuer: &issuer,
        subject: &subject,
    };
    assert_eq!(
        oidc::link(&pool, max, "Alex", PASSWORD.into())
            .await
            .unwrap(),
        owner
    );
    let login = oidc::authenticate(&pool, max, DEVICE).await.unwrap();

    for invalid in [
        Identity { issuer: "", ..X },
        Identity {
            issuer: "a\0b",
            ..X
        },
        Identity {
            issuer: &format!("{issuer}a"),
            ..X
        },
        Identity { subject: "", ..X },
        Identity {
            subject: "a\0b",
            ..X
        },
        Identity { subject: "é", ..X },
        Identity {
            subject: &"X".repeat(256),
            ..X
        },
    ] {
        unauthorized(oidc::link(&pool, invalid, "Alex", PASSWORD.into()).await);
        unauthorized(oidc::authenticate(&pool, invalid, DEVICE).await);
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
            oidc::authenticate(&pool, max, device).await,
            Err(SessionError::InvalidDevice)
        ));
    }
    assert!(
        sessions::resolve(&pool, &login.token, Some(DEVICE.id))
            .await
            .is_ok()
    );
}
