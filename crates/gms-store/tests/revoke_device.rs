// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{create_user, setup_admin},
    sessions::{Device, Login, SessionError, authenticate, resolve, revoke_device},
};
use sqlx::PgPool;
use uuid::Uuid;

const PASSWORD: &str = "sample password";

async fn login(pool: &PgPool, name: &str, id: &str) -> Login {
    authenticate(pool, name, PASSWORD.into(), Device { id, name: "Player" })
        .await
        .unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn both_the_account_and_session_must_match_for_revocation(pool: PgPool) {
    let admin = setup_admin(&pool, "Admin", PASSWORD.into()).await.unwrap();
    let user = create_user(&pool, admin, "Viewer", PASSWORD.into())
        .await
        .unwrap();
    let tv = login(&pool, "Viewer", "tv").await;
    let tablet = login(&pool, "Viewer", "tablet").await;
    let other = login(&pool, "Admin", "tv").await;
    let session = tv.session.id;

    for (account, id) in [
        (admin, session),
        (Uuid::new_v4(), session),
        (user, other.session.id),
    ] {
        assert!(matches!(
            revoke_device(&pool, admin, account, id).await,
            Err(SessionError::Unauthorized)
        ));
    }
    resolve(&pool, &tv.token, None).await.unwrap();
    let (a, b) = tokio::join!(
        revoke_device(&pool, admin, user, session),
        revoke_device(&pool, admin, user, session)
    );
    assert!(matches!(
        (a, b),
        (Ok(()), Err(SessionError::Unauthorized)) | (Err(SessionError::Unauthorized), Ok(()))
    ));
    assert!(matches!(
        resolve(&pool, &tv.token, None).await,
        Err(SessionError::Unauthorized)
    ));
    for kept in [tablet, other] {
        assert_eq!(
            resolve(&pool, &kept.token, None).await.unwrap().id,
            kept.session.id
        );
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_enabled_admins_can_revoke_an_unexpired_session(pool: PgPool) {
    let admin = setup_admin(&pool, "Admin", PASSWORD.into()).await.unwrap();
    let user = create_user(&pool, admin, "Viewer", PASSWORD.into())
        .await
        .unwrap();
    let tv = login(&pool, "Viewer", "tv").await;
    let session = tv.session.id;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(admin)
        .execute(&pool)
        .await
        .unwrap();
    for actor in [user, admin] {
        assert!(matches!(
            revoke_device(&pool, actor, user, session).await,
            Err(SessionError::Forbidden)
        ));
    }
    resolve(&pool, &tv.token, None).await.unwrap();
    sqlx::query("UPDATE users SET enabled=true WHERE id=$1")
        .bind(admin)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE sessions SET created_at=now()-interval '1 day', expires_at=now() WHERE id=$1",
    )
    .bind(session)
    .execute(&pool)
    .await
    .unwrap();
    assert!(matches!(
        revoke_device(&pool, admin, user, session).await,
        Err(SessionError::Unauthorized)
    ));
}
