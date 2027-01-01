// SPDX-License-Identifier: AGPL-3.0-or-later

//! The browser lists integration credentials without retrieving their secrets.

use gms_store::api_keys::{
    Error, MasterKey, authenticate, authenticated_id, create, issue, list, revoke_id, summaries,
};
use sqlx::PgPool;
use uuid::Uuid;

async fn admin(pool: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ('Robin','admin',true) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn summaries_need_no_credential_columns(pool: PgPool) {
    let actor = admin(&pool).await;
    let master = MasterKey::new([31; 32]);
    create(&pool, actor, &master, "Library").await.unwrap();
    // Expose just the public columns in this disposable database. A query
    // requesting a digest, nonce or ciphertext must fail here.
    sqlx::raw_sql(
        "ALTER TABLE api_keys RENAME TO private_keys;
         CREATE VIEW api_keys AS SELECT id,app,created_at,last_activity FROM private_keys;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let keys = summaries(&pool, actor).await.unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].app, "Library");
    assert!(keys[0].created.ends_with('Z'));
    assert!(keys[0].last_activity.ends_with('Z'));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn new_credentials_work_with_the_existing_api_and_revoke_by_unique_id(pool: PgPool) {
    let actor = admin(&pool).await;
    let master = MasterKey::new([10; 32]);
    let first = issue(&pool, actor, &master, "Same").await.unwrap();
    let second = issue(&pool, actor, &master, "Same").await.unwrap();
    assert!(first.token != second.token);
    let api = list(&pool, actor, &master).await.unwrap();
    assert!(api[0].token == *first.token && api[1].token == *second.token);
    assert_eq!(
        authenticated_id(&pool, &master, &first.token)
            .await
            .unwrap(),
        Some(first.id)
    );
    let keys = summaries(&pool, actor).await.unwrap();
    assert_eq!(
        keys.iter().map(|k| k.id).collect::<Vec<_>>(),
        [first.id, second.id]
    );
    revoke_id(&pool, actor, first.id).await.unwrap();
    assert!(!authenticate(&pool, &master, &first.token).await.unwrap());
    assert!(authenticate(&pool, &master, &second.token).await.unwrap());
    assert_eq!(summaries(&pool, actor).await.unwrap().len(), 1);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn browser_operations_require_an_enabled_admin_and_preserve_keys_on_failure(pool: PgPool) {
    let actor = admin(&pool).await;
    let master = MasterKey::new([15; 32]);
    let key = issue(&pool, actor, &master, "Original").await.unwrap();
    assert!(matches!(
        issue(&pool, actor, &MasterKey::new([9; 32]), "Other").await,
        Err(Error::Unavailable)
    ));
    let user =
        sqlx::query_scalar("INSERT INTO users(username,enabled) VALUES ('Lee',true) RETURNING id")
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    for unauthorized in [actor, user, Uuid::new_v4()] {
        assert!(matches!(
            summaries(&pool, unauthorized).await,
            Err(Error::Forbidden)
        ));
        assert!(matches!(
            issue(&pool, unauthorized, &master, "Other").await,
            Err(Error::Forbidden)
        ));
        assert_eq!(
            revoke_id(&pool, unauthorized, key.id).await,
            Err(Error::Forbidden)
        );
    }
    assert!(authenticate(&pool, &master, &key.token).await.unwrap());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM api_keys")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}
