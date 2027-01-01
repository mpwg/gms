// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device-bound Quick Connect approval and one-time session exchange.

use gms_auth::{issue_token, token_digest};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    accounts::Role,
    sessions::{self, Device, Login, Session},
};

pub struct Client<'a> {
    pub app_name: &'a str,
    pub app_version: &'a str,
    pub device: Device<'a>,
}

#[derive(sqlx::FromRow)]
pub struct Challenge {
    #[sqlx(skip)]
    pub secret: String,
    pub code: String,
    pub authenticated: bool,
    pub date_added: String,
    pub app_name: String,
    pub app_version: String,
    pub device_id: String,
    pub device_name: String,
}

#[derive(Debug, thiserror::Error)]
pub enum QuickError {
    #[error("invalid Quick Connect request")]
    Invalid,
    #[error("Quick Connect challenge unavailable")]
    NotFound,
    #[error("Quick Connect authorization denied")]
    Forbidden,
    #[error("Quick Connect service unavailable")]
    Unavailable,
    #[error("Quick Connect limit exceeded")]
    Limited,
}

impl From<sqlx::Error> for QuickError {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}

impl Client<'_> {
    fn validate(&self) -> Result<(), QuickError> {
        for field in [
            self.app_name,
            self.app_version,
            self.device.id,
            self.device.name,
        ] {
            if field.trim().is_empty()
                || field.chars().count() > 256
                || field.chars().any(char::is_control)
            {
                return Err(QuickError::Invalid);
            }
        }
        Ok(())
    }
}

/// Issue a five-minute challenge. The displayed code comes from independent
/// randomness and conveys no portion of the bearer secret.
pub async fn initiate(pool: &PgPool, client: Client<'_>) -> Result<Challenge, QuickError> {
    client.validate()?;
    let mut tx = pool.begin().await?;
    // Serialize only initiations, across all processes sharing this database.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('gms.quick_connect.initiate')::bigint)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM quick_connect WHERE expires_at<=clock_timestamp()")
        .execute(&mut *tx)
        .await?;
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM quick_connect")
        .fetch_one(&mut *tx)
        .await?;
    if open >= 256 {
        return Err(QuickError::Limited);
    }
    let secret = issue_token().map_err(|_| QuickError::Unavailable)?;
    let digest = token_digest(&secret);
    // Keep only decimal digits from uniform hexadecimal output. Retry short
    // results or a collision with another outstanding code.
    for _ in 0..8 {
        let code: String = issue_token()
            .map_err(|_| QuickError::Unavailable)?
            .chars()
            .filter(char::is_ascii_digit)
            .take(6)
            .collect();
        if code.len() != 6 {
            continue;
        }
        let created = sqlx::query(
            "INSERT INTO quick_connect(secret_digest, code, device_id, device_name, app_name, app_version)
             VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT (code) DO NOTHING",
        )
        .bind(digest.as_slice())
        .bind(code)
        .bind(client.device.id)
        .bind(client.device.name)
        .bind(client.app_name)
        .bind(client.app_version)
        .execute(&mut *tx).await?;
        if created.rows_affected() == 1 {
            let result = lookup(&mut tx, &secret).await?;
            tx.commit().await?;
            return Ok(result);
        }
    }
    Err(QuickError::Unavailable)
}

/// Poll using the bearer secret. A consumed or expired request is no longer visible.
pub async fn state(pool: &PgPool, secret: &str) -> Result<Challenge, QuickError> {
    lookup(&mut *pool.acquire().await?, secret).await
}

async fn lookup(db: &mut PgConnection, secret: &str) -> Result<Challenge, QuickError> {
    if secret.len() != 64 {
        return Err(QuickError::NotFound);
    }
    let mut result: Challenge = sqlx::query_as(
        r#"SELECT code, device_id, device_name, app_name, app_version,
                  approved_session_id IS NOT NULL AS authenticated,
                  to_char(date_added AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS date_added
           FROM quick_connect q
           WHERE secret_digest=$1 AND expires_at>clock_timestamp()
             AND (approved_session_id IS NULL OR EXISTS (
                 SELECT FROM sessions s JOIN users u ON u.id=s.user_id
                 WHERE s.id=q.approved_session_id AND u.enabled
                   AND s.revoked_at IS NULL AND s.expires_at>clock_timestamp()
             ))"#,
    )
    .bind(token_digest(secret).as_slice())
    .fetch_optional(db).await?
    .ok_or(QuickError::NotFound)?;
    result.secret = secret.to_owned();
    Ok(result)
}

/// Approve only for the signed-in account. Five failed confirmations within
/// one minute block further attempts by that account until the oldest expires.
pub async fn authorize(pool: &PgPool, session: &Session, code: &str) -> Result<(), QuickError> {
    let mut tx = pool.begin().await?;
    // Lock the account to serialize attempts across its devices. A session
    // object can outlive a logout, so recheck its database identity here.
    sqlx::query(
        "SELECT u.id FROM users u JOIN sessions s ON s.user_id=u.id
         WHERE u.id=$1 AND s.id=$2 AND s.device_id=$3 AND u.enabled
           AND s.revoked_at IS NULL AND s.expires_at>clock_timestamp()
         FOR UPDATE OF u FOR SHARE OF s",
    )
    .bind(session.user_id)
    .bind(session.id)
    .bind(session.device_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(QuickError::Forbidden)?;
    sqlx::query(
        "DELETE FROM quick_connect_failures
         WHERE user_id=$1 AND failed_at <= clock_timestamp() - interval '1 minute'",
    )
    .bind(session.user_id)
    .execute(&mut *tx)
    .await?;
    let failures: i64 =
        sqlx::query_scalar("SELECT count(*) FROM quick_connect_failures WHERE user_id=$1")
            .bind(session.user_id)
            .fetch_one(&mut *tx)
            .await?;
    if failures >= 5 {
        return Err(QuickError::Limited);
    }

    let valid = code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit());
    if valid {
        let updated = sqlx::query(
            "UPDATE quick_connect SET approved_session_id=$2, date_added=clock_timestamp()
             WHERE code=$1 AND approved_session_id IS NULL AND expires_at>clock_timestamp()",
        )
        .bind(code)
        .bind(session.id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 1 {
            tx.commit().await?;
            return Ok(());
        }
    }
    sqlx::query("INSERT INTO quick_connect_failures(user_id) VALUES ($1)")
        .bind(session.user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Err(if valid {
        QuickError::NotFound
    } else {
        QuickError::Invalid
    })
}

/// Exchange exactly once for the original client. Consume the challenge and
/// create the new device session in one transaction, or roll back both.
pub async fn exchange(
    pool: &PgPool,
    secret: &str,
    client: Client<'_>,
) -> Result<Login, QuickError> {
    client.validate()?;
    if secret.len() != 64 {
        return Err(QuickError::NotFound);
    }
    let mut tx = pool.begin().await?;
    let approved: Uuid = sqlx::query_scalar(
        "DELETE FROM quick_connect
         WHERE secret_digest=$1 AND device_id=$2 AND device_name=$3
           AND app_name=$4 AND app_version=$5
           AND approved_session_id IS NOT NULL AND expires_at>clock_timestamp()
         RETURNING approved_session_id",
    )
    .bind(token_digest(secret).as_slice())
    .bind(client.device.id)
    .bind(client.device.name)
    .bind(client.app_name)
    .bind(client.app_version)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(QuickError::NotFound)?;
    let (user, name, role): (Uuid, String, Role) = sqlx::query_as(
        "SELECT u.id, u.username, u.role FROM users u JOIN sessions s ON s.user_id=u.id
         WHERE s.id=$1 AND u.enabled AND s.revoked_at IS NULL
           AND s.expires_at>clock_timestamp() FOR SHARE",
    )
    .bind(approved)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(QuickError::Forbidden)?;
    let login = sessions::issue_login(&mut tx, user, name, role, client.device)
        .await
        .map_err(|_| QuickError::Unavailable)?;
    tx.commit().await?;
    Ok(login)
}
