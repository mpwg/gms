// SPDX-License-Identifier: AGPL-3.0-or-later

//! Explicitly uploaded account images.

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    accounts::Role,
    posters::{self, Format},
    sessions::Session,
};

#[derive(sqlx::FromRow)]
pub struct Image {
    pub tag: Uuid,
    pub format: Format,
    pub length: i32,
    pub data: Option<Vec<u8>>,
}

/// Read the published version and its metadata in one snapshot. For HEAD
/// the image data stays in PostgreSQL.
pub async fn get(pool: &PgPool, user: Uuid, include_data: bool) -> sqlx::Result<Option<Image>> {
    sqlx::query_as(
        "SELECT i.tag, i.format, octet_length(i.data) AS length,
                CASE WHEN $2 THEN i.data END AS data
         FROM user_images i JOIN users u ON u.id=i.user_id
         WHERE u.id=$1 AND u.enabled",
    )
    .bind(user)
    .bind(include_data)
    .fetch_optional(pool)
    .await
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("inactive session")]
    Unauthorized,
    #[error("cannot change another account's image")]
    Forbidden,
    #[error("account not found")]
    NotFound,
    #[error("invalid image")]
    Invalid,
    #[error("image format does not match the declared type")]
    WrongFormat,
    #[error("account image storage unavailable")]
    Database(#[from] sqlx::Error),
}

async fn authorize<'a>(
    pool: &'a PgPool,
    session: &Session,
    user: Uuid,
) -> Result<Transaction<'a, Postgres>, Error> {
    let mut tx = pool.begin().await?;
    // As in policy updates, lock the actor, then the target, then the session.
    // A login may have expired or been revoked while the upload was in flight.
    let role: Role = sqlx::query_scalar("SELECT role FROM users WHERE id=$1 AND enabled FOR SHARE")
        .bind(session.user_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Unauthorized)?;
    if user != session.user_id {
        if role != Role::Admin {
            return Err(Error::Forbidden);
        }
        sqlx::query("SELECT id FROM users WHERE id=$1 AND enabled FOR SHARE")
            .bind(user)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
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
    Ok(tx)
}

pub async fn save(
    pool: &PgPool,
    session: &Session,
    user: Uuid,
    declared: Format,
    data: &[u8],
) -> Result<(), Error> {
    let actual = posters::validate(data).map_err(|_| Error::Invalid)?;
    if !matches!(
        (declared, &actual),
        (Format::Png, Format::Png) | (Format::Jpeg, Format::Jpeg)
    ) {
        return Err(Error::WrongFormat);
    }
    let mut tx = authorize(pool, session, user).await?;
    sqlx::query(
        "INSERT INTO user_images(user_id,format,data) VALUES ($1,$2,$3)
         ON CONFLICT (user_id) DO UPDATE SET
           format=EXCLUDED.format, data=EXCLUDED.data, tag=EXCLUDED.tag
         WHERE user_images.data IS DISTINCT FROM EXCLUDED.data",
    )
    .bind(user)
    .bind(actual)
    .bind(data)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn delete(pool: &PgPool, session: &Session, user: Uuid) -> Result<(), Error> {
    let mut tx = authorize(pool, session, user).await?;
    sqlx::query("DELETE FROM user_images WHERE user_id=$1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
