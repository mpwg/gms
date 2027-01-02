// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{self, AccountError, Role},
    startup,
};
use sqlx::{PgPool, migrate::Migrator};
use uuid::Uuid;

static MIGRATIONS: Migrator = sqlx::migrate!();

async fn assert_closed(pool: &PgPool) {
    let claim = accounts::setup_admin(pool, "Taylor", "fixture".into()).await;
    assert!(matches!(claim, Err(AccountError::AlreadyConfigured)));
}

async fn upgrade(pool: &PgPool, admins: &[&str], owner: Option<&str>) -> sqlx::Result<()> {
    MIGRATIONS.run_to(10, pool).await?;
    let server: Uuid = sqlx::query_scalar(
        "UPDATE server_identity SET configured=true, wizard_finished=true RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    sqlx::query("INSERT INTO users (username,enabled) VALUES ('Lee',true)")
        .execute(pool)
        .await?;
    for name in admins {
        sqlx::query("INSERT INTO users (username,role,enabled) VALUES ($1,'admin',true)")
            .bind(name)
            .execute(pool)
            .await?;
    }
    let users = || {
        sqlx::query_as::<_, (String, Uuid)>("SELECT username,id FROM users ORDER BY username")
            .fetch_all(pool)
    };
    let original = users().await?;

    MIGRATIONS.run_to(11, pool).await?;
    let settings = startup::settings(pool).await.unwrap();
    assert_eq!(settings.id, server);
    assert!(settings.configured && settings.wizard_finished);
    assert_eq!(users().await?, original);
    assert_eq!(settings.owner_name.as_deref(), owner);
    assert_closed(pool).await;
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_without_admins_keeps_setup_closed(pool: PgPool) -> sqlx::Result<()> {
    upgrade(&pool, &[], None).await
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_identifies_the_sole_admin(pool: PgPool) -> sqlx::Result<()> {
    upgrade(&pool, &["Robin"], Some("Robin")).await
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_does_not_guess_between_admins(pool: PgPool) -> sqlx::Result<()> {
    upgrade(&pool, &["Robin", "Alex"], None).await
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn promotion_and_owner_deletion_do_not_transfer_or_reopen_setup(
    pool: PgPool,
) -> sqlx::Result<()> {
    MIGRATIONS.run_to(10, &pool).await?;
    MIGRATIONS.run_to(11, &pool).await?;
    let owner = accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let user = accounts::create_user(&pool, owner, "Alex", "fixture".into())
        .await
        .unwrap();
    // The setup owner comes from 0011. Promote through the current policy
    // API only after migrating this existing account to today's schema.
    assert_eq!(
        startup::settings(&pool)
            .await
            .unwrap()
            .owner_name
            .as_deref(),
        Some("Robin")
    );
    MIGRATIONS.run(&pool).await?;
    accounts::set_role(&pool, owner, user, Role::Admin)
        .await
        .unwrap();
    let settings = startup::settings(&pool).await.unwrap();
    assert_eq!(settings.owner_name.as_deref(), Some("Robin"));

    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await?;
    accounts::require_admin(&pool, user).await.unwrap();
    let owner_id: Option<Uuid> = sqlx::query_scalar("SELECT setup_owner FROM server_identity")
        .fetch_one(&pool)
        .await?;
    assert_eq!(owner_id, None);
    let remaining = startup::settings(&pool).await.unwrap();
    assert!(remaining.configured);
    assert_eq!(remaining.owner_name, None);
    assert_closed(&pool).await;
    Ok(())
}
