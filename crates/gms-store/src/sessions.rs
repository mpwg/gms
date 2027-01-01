// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device-bound sessions. Only the digest of each bearer token enters PostgreSQL.

use crate::accounts::{AccountError, Role, admin_transaction};
use gms_auth::{AuthError, issue_token, token_digest, verify_password};
use sqlx::PgPool;
use uuid::Uuid;

/// Device information supplied by a client during login.
pub struct Device<'a> {
    pub id: &'a str,
    pub name: &'a str,
}

/// Current account and device information for an active session.
#[derive(sqlx::FromRow)]
pub struct Session {
    pub id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub role: Role,
    pub device_id: Uuid,
    pub external_id: String,
    pub device_name: String,
}

#[derive(sqlx::FromRow)]
pub struct Profile {
    pub server_id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub role: Role,
    pub libraries: Vec<Uuid>,
    pub has_password: bool,
    pub last_login: String,
    pub last_activity: String,
}

/// Read the identity, grants and most recent login or playback activity
/// from one snapshot. Recheck that the session is still valid.
pub async fn profile(pool: &PgPool, session: &Session) -> Result<Profile, SessionError> {
    sqlx::query_as(
        r#"SELECT server.id AS server_id, u.id AS user_id, u.username, u.role,
                  ARRAY(SELECT library_id FROM library_grants WHERE user_id=u.id ORDER BY library_id) AS libraries,
                  EXISTS(SELECT FROM credentials WHERE user_id=u.id) AS has_password,
                  to_char(logins.latest AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS last_login,
                  to_char(greatest(logins.latest,
                          (SELECT max(last_seen_at) FROM playback_sessions WHERE user_id=u.id))
                          AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS last_activity
           FROM users u JOIN sessions s ON s.user_id=u.id
           CROSS JOIN server_identity server
           CROSS JOIN LATERAL (SELECT max(created_at) AS latest FROM sessions WHERE user_id=u.id) logins
           WHERE s.id=$1 AND u.id=$2 AND u.enabled AND s.revoked_at IS NULL AND s.expires_at>now()"#
    )
    .bind(session.id)
    .bind(session.user_id)
    .fetch_optional(pool)
    .await?
    .ok_or(SessionError::Unauthorized)
}

/// Present the secret token to the client once and omit it from logs.
pub struct Login {
    pub session: Session,
    pub token: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("invalid credentials or session")]
    Unauthorized,
    #[error("account is not permitted to perform this action")]
    Forbidden,
    #[error("invalid device information")]
    InvalidDevice,
    #[error("session processing unavailable")]
    Unavailable,
}

impl From<sqlx::Error> for SessionError {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}

impl From<AuthError> for SessionError {
    fn from(_: AuthError) -> Self {
        Self::Unavailable
    }
}

#[derive(sqlx::FromRow)]
struct VerifiedAccount {
    username: String,
    role: Role,
    enabled: bool,
}

/// Replaces the account's session on this device with a new 30-day session.
///
/// # Errors
/// Rejects invalid device information, disabled accounts and invalid credentials.
pub async fn authenticate(
    pool: &PgPool,
    username: &str,
    password: String,
    device: Device<'_>,
) -> Result<Login, SessionError> {
    if device.id.trim().is_empty() || device.id.contains('\0') || device.name.contains('\0') {
        return Err(SessionError::InvalidDevice);
    }
    let username = username.trim();
    let account: Option<(Uuid, String)> = if username.contains('\0') {
        None
    } else {
        sqlx::query_as(
            "SELECT u.id, c.password_hash FROM users u JOIN credentials c ON c.user_id = u.id
             WHERE u.login_key = gms_login_key($1)",
        )
        .bind(username)
        .fetch_optional(pool)
        .await?
    };

    // Keep a copy of the exact PHC string for the conditional read below.
    // Do the expensive work without holding a connection or a row lock.
    let verified =
        verify_password(password, account.as_ref().map(|(_, hash)| hash.clone())).await?;
    let (user_id, hash) = account
        .filter(|_| verified)
        .ok_or(SessionError::Unauthorized)?;

    let mut tx = pool.begin().await?;
    let account: VerifiedAccount = sqlx::query_as(
        "SELECT u.username, u.role, u.enabled FROM users u JOIN credentials c ON c.user_id = u.id
         WHERE u.id = $1 AND u.login_key = gms_login_key($2)
           AND c.password_hash = $3 FOR SHARE",
    )
    .bind(user_id)
    .bind(username)
    .bind(hash)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(SessionError::Unauthorized)?;

    // Reveal the disabled status only after verifying the current password.
    if !account.enabled {
        return Err(SessionError::Forbidden);
    }

    let login = issue_login(&mut tx, user_id, account.username, account.role, device).await?;
    tx.commit().await?;
    Ok(login)
}

/// Issue a session in the caller's transaction after it has verified and
/// locked the active account and its sign-in method.
pub(crate) async fn issue_login(
    db: &mut sqlx::PgConnection,
    user_id: Uuid,
    username: String,
    role: Role,
    device: Device<'_>,
) -> Result<Login, SessionError> {
    let device_id: Uuid = sqlx::query_scalar(
        "INSERT INTO devices (user_id, external_id, name) VALUES ($1, $2, $3)
         ON CONFLICT (user_id, external_id) DO UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(user_id)
    .bind(device.id)
    .bind(device.name)
    .fetch_one(&mut *db)
    .await?;
    // The device upsert holds the row lock until commit. Concurrent logins for
    // this account and device replace each other in that same order.
    sqlx::query(
        "UPDATE sessions SET revoked_at=now()
         WHERE user_id=$1 AND device_id=$2 AND revoked_at IS NULL",
    )
    .bind(user_id)
    .bind(device_id)
    .execute(&mut *db)
    .await?;
    let token = issue_token()?;
    let id = sqlx::query_scalar(
        "INSERT INTO sessions (user_id, device_id, token_digest, expires_at)
         VALUES ($1, $2, $3, now() + interval '30 days') RETURNING id",
    )
    .bind(user_id)
    .bind(device_id)
    .bind(token_digest(&token).as_slice())
    .fetch_one(&mut *db)
    .await?;
    let session = Session {
        id,
        user_id,
        username,
        role,
        device_id,
        external_id: device.id.to_owned(),
        device_name: device.name.to_owned(),
    };
    Ok(Login { session, token })
}

fn presented_digest(token: &str, external_id: Option<&str>) -> Result<[u8; 32], SessionError> {
    if token.len() != 64 || external_id.is_some_and(|id| id.contains('\0')) {
        return Err(SessionError::Unauthorized);
    }
    Ok(token_digest(token))
}

/// Looks up the current role and checks any device ID supplied by the client.
///
/// # Errors
/// Rejects unknown, expired, revoked or mismatched sessions and disabled accounts.
pub async fn resolve(
    pool: &PgPool,
    token: &str,
    external_id: Option<&str>,
) -> Result<Session, SessionError> {
    let digest = presented_digest(token, external_id)?;
    sqlx::query_as(
        "SELECT s.id, s.user_id, u.username, u.role, s.device_id, d.external_id, d.name AS device_name
         FROM sessions s JOIN users u ON u.id = s.user_id
         JOIN devices d ON d.id = s.device_id AND d.user_id = s.user_id
         WHERE s.token_digest = $1 AND ($2::text IS NULL OR d.external_id = $2)
           AND u.enabled AND s.revoked_at IS NULL AND s.expires_at > now()",
    )
    .bind(digest.as_slice())
    .bind(external_id)
    .fetch_optional(pool)
    .await?
    .ok_or(SessionError::Unauthorized)
}

/// Atomically revokes the active session presented by the client.
///
/// # Errors
/// Rejects tokens and device IDs that cannot be resolved.
pub async fn logout(
    pool: &PgPool,
    token: &str,
    external_id: Option<&str>,
) -> Result<(), SessionError> {
    let digest = presented_digest(token, external_id)?;
    let result = sqlx::query(
        "UPDATE sessions s SET revoked_at = now()
         FROM users u JOIN devices d ON d.user_id = u.id
         WHERE u.id = s.user_id AND d.id = s.device_id
           AND s.token_digest = $1 AND ($2::text IS NULL OR d.external_id = $2)
           AND u.enabled AND s.revoked_at IS NULL AND s.expires_at > now()",
    )
    .bind(digest.as_slice())
    .bind(external_id)
    .execute(pool)
    .await?;
    if result.rows_affected() != 1 {
        return Err(SessionError::Unauthorized);
    }
    Ok(())
}

/// Revokes a session by ID. The actor must come from an authenticated session.
///
/// # Errors
/// Requires an enabled administrator and an unexpired, unrevoked session.
pub async fn revoke(pool: &PgPool, actor: Uuid, session_id: Uuid) -> Result<(), SessionError> {
    let mut tx = admin_transaction(pool, actor)
        .await
        .map_err(|error| match error {
            AccountError::Forbidden => SessionError::Forbidden,
            _ => SessionError::Unavailable,
        })?;
    let result = sqlx::query(
        "UPDATE sessions SET revoked_at = now()
         WHERE id = $1 AND revoked_at IS NULL AND expires_at > now()",
    )
    .bind(session_id)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err(SessionError::Unauthorized);
    }
    tx.commit().await?;
    Ok(())
}
