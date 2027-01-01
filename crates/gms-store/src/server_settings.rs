// SPDX-License-Identifier: AGPL-3.0-or-later

//! Global policy and scheduling settings.

use crate::accounts::{AccountError, admin_transaction};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Policy only. This flag does not imply a capable or connected worker.
    pub allow_video_transcoding: bool,
    /// None disables automatic manager refreshes only.
    pub refresh_minutes: Option<u16>,
}

fn minutes(raw: Option<i32>) -> sqlx::Result<Option<u16>> {
    raw.map(u16::try_from)
        .transpose()
        .map_err(|error| sqlx::Error::Decode(Box::new(error)))
}

pub async fn load(pool: &PgPool, actor: Uuid) -> Result<Settings, AccountError> {
    let (allow_video_transcoding, interval) = sqlx::query_as(
        "SELECT allow_video_transcoding,refresh_minutes FROM server_identity
         WHERE EXISTS(SELECT FROM users WHERE id=$1 AND role='admin' AND enabled)",
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?
    .ok_or(AccountError::Forbidden)?;
    Ok(Settings {
        allow_video_transcoding,
        refresh_minutes: minutes(interval)?,
    })
}

pub async fn set_video(pool: &PgPool, actor: Uuid, enabled: bool) -> Result<(), AccountError> {
    let mut tx = admin_transaction(pool, actor).await?;
    sqlx::query("UPDATE server_identity SET allow_video_transcoding=$1 RETURNING singleton")
        .bind(enabled)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn set_refresh(
    pool: &PgPool,
    actor: Uuid,
    minutes: Option<u16>,
) -> Result<(), AccountError> {
    let mut tx = admin_transaction(pool, actor).await?;
    if minutes.is_some_and(|n| !(1..=1440).contains(&n)) {
        return Err(AccountError::Invalid);
    }
    sqlx::query("UPDATE server_identity SET refresh_minutes=$1 RETURNING singleton")
        .bind(minutes.map(i32::from))
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Internal scheduler read. Administration requests use [`load`].
pub async fn refresh_minutes(pool: &PgPool) -> sqlx::Result<Option<u16>> {
    let raw = sqlx::query_scalar("SELECT refresh_minutes FROM server_identity")
        .fetch_one(pool)
        .await?;
    minutes(raw)
}
