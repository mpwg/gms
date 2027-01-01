// SPDX-License-Identifier: AGPL-3.0-or-later

//! Server settings for the setup wizard.

use crate::accounts::{AccountError, admin_transaction};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub struct Settings {
    pub id: Uuid,
    pub configured: bool,
    pub wizard_finished: bool,
    pub owner_name: Option<String>,
    pub server_name: String,
    pub ui_culture: String,
    pub metadata_country: String,
    pub metadata_language: String,
}

pub struct Changes {
    pub server_name: Option<String>,
    pub ui_culture: Option<String>,
    pub metadata_country: Option<String>,
    pub metadata_language: Option<String>,
}

pub async fn settings(pool: &PgPool) -> Result<Settings, AccountError> {
    Ok(sqlx::query_as(
        "SELECT s.id, s.configured, s.wizard_finished, u.username AS owner_name,
                s.server_name, s.ui_culture, s.metadata_country, s.metadata_language
         FROM server_identity s LEFT JOIN users u ON u.id=s.setup_owner",
    )
    .fetch_one(pool)
    .await?)
}

async fn edit(
    pool: &PgPool,
    actor: Option<Uuid>,
) -> Result<Transaction<'_, Postgres>, AccountError> {
    if let Some(admin) = actor {
        return admin_transaction(pool, admin).await;
    }
    let mut tx = pool.begin().await?;
    if sqlx::query_scalar("SELECT configured FROM server_identity FOR UPDATE")
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(AccountError::Forbidden);
    }
    Ok(tx)
}

pub async fn configure(
    pool: &PgPool,
    actor: Option<Uuid>,
    changes: Changes,
) -> Result<(), AccountError> {
    let mut tx = edit(pool, actor).await?;
    for field in [
        &changes.server_name,
        &changes.ui_culture,
        &changes.metadata_country,
        &changes.metadata_language,
    ]
    .into_iter()
    .flatten()
    {
        if field.chars().any(char::is_control) || field.len() > 256 {
            return Err(AccountError::Invalid);
        }
    }
    sqlx::query(
        "UPDATE server_identity SET server_name=COALESCE($1,server_name),
        ui_culture=COALESCE($2,ui_culture), metadata_country=COALESCE($3,metadata_country),
        metadata_language=COALESCE($4,metadata_language)",
    )
    .bind(changes.server_name)
    .bind(changes.ui_culture)
    .bind(changes.metadata_country)
    .bind(changes.metadata_language)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn remote_access(
    pool: &PgPool,
    actor: Option<Uuid>,
    enabled: bool,
) -> Result<(), AccountError> {
    let mut tx = edit(pool, actor).await?;
    sqlx::query("UPDATE server_identity SET remote_access=$1")
        .bind(enabled)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn finish(pool: &PgPool, actor: Option<Uuid>) -> Result<(), AccountError> {
    if let Some(admin) = actor {
        let mut tx = admin_transaction(pool, admin).await?;
        sqlx::query("UPDATE server_identity SET wizard_finished=true WHERE configured")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(());
    }
    let saved = sqlx::query(
        "UPDATE server_identity SET wizard_finished=true WHERE configured AND NOT wizard_finished",
    )
    .execute(pool)
    .await?;
    if saved.rows_affected() != 1 {
        return Err(AccountError::Forbidden);
    }
    Ok(())
}
