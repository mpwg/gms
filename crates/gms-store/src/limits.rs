// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-account playback limits.

use sqlx::PgPool;
use uuid::Uuid;

use crate::{accounts::Role, sessions::Session, slots};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct Limits {
    pub max_streams: Option<i32>,
    /// Bits per second for remote playback.
    pub remote_bitrate: Option<i64>,
}

/// Internal policy lookup. HTTP callers must authorize the administrator.
pub async fn get(pool: &PgPool, user: Uuid) -> sqlx::Result<Option<Limits>> {
    sqlx::query_as("SELECT max_streams,remote_bitrate FROM users WHERE id=$1")
        .bind(user)
        .fetch_optional(pool)
        .await
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("administrator session required")]
    Unauthorized,
    #[error("administrator privileges required")]
    Forbidden,
    #[error("account not found")]
    NotFound,
    #[error("limits must be positive")]
    Invalid,
    #[error("account limits unavailable")]
    Database(#[from] sqlx::Error),
}

/// Replace both limits without changing the account's role or access.
pub async fn set(
    pool: &PgPool,
    session: &Session,
    user: Uuid,
    limits: Limits,
) -> Result<(), Error> {
    if limits.max_streams.is_some_and(|n| n <= 0) || limits.remote_bitrate.is_some_and(|n| n <= 0) {
        return Err(Error::Invalid);
    }

    let mut tx = pool.begin().await?;
    // Match playback's lock order. Two administrators changing each
    // other's limits must also take the account locks in the same order.
    slots::lock(&mut tx, user).await?;
    let accounts: Vec<(Uuid, Role, bool)> = sqlx::query_as(
        "SELECT id,role,enabled FROM users WHERE id IN ($1,$2)
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(session.user_id)
    .bind(user)
    .fetch_all(&mut *tx)
    .await?;
    if !accounts.contains(&(session.user_id, Role::Admin, true)) {
        return Err(Error::Forbidden);
    }
    sqlx::query(
        "SELECT id FROM sessions WHERE id=$1 AND user_id=$2 AND device_id=$3
         AND revoked_at IS NULL AND expires_at>clock_timestamp() FOR SHARE",
    )
    .bind(session.id)
    .bind(session.user_id)
    .bind(session.device_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Unauthorized)?;
    if !accounts.iter().any(|(id, _, _)| *id == user) {
        return Err(Error::NotFound);
    }
    sqlx::query("UPDATE users SET max_streams=$2,remote_bitrate=$3 WHERE id=$1")
        .bind(user)
        .bind(limits.max_streams)
        .bind(limits.remote_bitrate)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
