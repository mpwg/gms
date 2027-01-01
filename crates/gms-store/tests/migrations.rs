// SPDX-License-Identifier: AGPL-3.0-or-later

use sqlx::{PgPool, migrate::Migrator};
use uuid::Uuid;

static MIGRATIONS: Migrator = sqlx::migrate!();

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn two_startups_share_one_server_identity(pool: PgPool) {
    MIGRATIONS.run(&pool).await.unwrap();
    let ids = || async {
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM server_identity")
            .fetch_all(&pool)
            .await
            .unwrap()
    };
    let original = ids().await;
    assert_eq!(original.len(), 1);
    MIGRATIONS.run(&pool).await.unwrap();
    assert_eq!(ids().await, original);
    assert!(
        sqlx::query("INSERT INTO server_identity DEFAULT VALUES")
            .execute(&pool)
            .await
            .is_err()
    );
}

async fn grant(pool: &PgPool) -> (Uuid, Uuid) {
    let user: Uuid =
        sqlx::query_scalar("INSERT INTO users (username) VALUES ('Renée') RETURNING id")
            .fetch_one(pool)
            .await
            .unwrap();
    let library: Uuid = sqlx::query_scalar(
        "INSERT INTO libraries (name, kind) VALUES ('Cinema', 'movies') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO library_grants (user_id, library_id) VALUES ($1, $2)")
        .bind(user)
        .bind(library)
        .execute(pool)
        .await
        .unwrap();
    (user, library)
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn database_enforces_unique_logins_and_grants(pool: PgPool) {
    MIGRATIONS.run(&pool).await.unwrap();
    let (_, library) = grant(&pool).await;
    for name in ["  RENÉE ", "Rene\u{301}e"] {
        let err = sqlx::query("INSERT INTO users (username) VALUES ($1)")
            .bind(name)
            .execute(&pool)
            .await
            .unwrap_err();
        assert!(err.as_database_error().unwrap().is_unique_violation());
    }
    let err = sqlx::query("INSERT INTO library_grants (user_id, library_id) VALUES ($1,$2)")
        .bind(Uuid::new_v4())
        .bind(library)
        .execute(&pool)
        .await
        .unwrap_err();
    assert!(err.as_database_error().unwrap().is_foreign_key_violation());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM library_grants")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_keeps_server_accounts_and_permissions(pool: PgPool) {
    MIGRATIONS.run_to(2, &pool).await.unwrap();
    let (user, library) = grant(&pool).await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM server_identity")
        .fetch_one(&pool)
        .await
        .unwrap();
    MIGRATIONS.run(&pool).await.unwrap();
    let state: (Uuid, Uuid, Uuid) = sqlx::query_as(
        "SELECT id, user_id, library_id FROM server_identity CROSS JOIN library_grants",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, (id, user, library));
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT to_regclass('sessions') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap()
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn session_requires_its_own_device_and_disappears_on_revocation(pool: PgPool) {
    MIGRATIONS.run(&pool).await.unwrap();
    let (a, _) = grant(&pool).await;
    let b: Uuid = sqlx::query_scalar("INSERT INTO users (username) VALUES ('Robin') RETURNING id")
        .fetch_one(&pool)
        .await
        .unwrap();
    let device: Uuid = sqlx::query_scalar(
        "INSERT INTO devices (user_id, external_id, name) VALUES ($1,'TV-1','TV') RETURNING id",
    )
    .bind(a)
    .fetch_one(&pool)
    .await
    .unwrap();
    let insert = |user: Uuid| {
        sqlx::query("INSERT INTO sessions (user_id,device_id,token_digest,expires_at) VALUES ($1,$2,$3,now()+interval '1 day')")
        .bind(user).bind(device).bind(vec![1u8;32])
    };
    let err = insert(b).execute(&pool).await.unwrap_err();
    assert!(err.as_database_error().unwrap().is_foreign_key_violation());
    insert(a).execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM devices WHERE id = $1")
        .bind(device)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn initialization_returns_the_persisted_server_id(pool: PgPool) {
    let first = gms_store::initialize(&pool).await.unwrap();
    assert!(!first.is_nil());
    let saved: Uuid = sqlx::query_scalar("SELECT id FROM server_identity")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(first, saved);
    assert_eq!(gms_store::initialize(&pool).await.unwrap(), saved);
}
