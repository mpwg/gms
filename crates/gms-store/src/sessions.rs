// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device-bound sessions. Only the digest of each bearer token enters PostgreSQL.

use crate::{
    accounts::{AccountError, Role, admin_transaction},
    policy::SyncPlayAccess,
};
use gms_auth::{AuthError, issue_token, token_digest, verify_password};
use sqlx::{FromRow, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

/// Device information supplied by a client during login.
pub struct Device<'a> {
    pub id: &'a str,
    pub name: &'a str,
}

/// Device and optional client metadata supplied by the app at sign-in.
pub struct Client<'a> {
    pub app_name: &'a str,
    pub app_version: &'a str,
    pub device: Device<'a>,
}

impl<'a> From<Device<'a>> for Client<'a> {
    fn from(device: Device<'a>) -> Self {
        Self {
            device,
            app_name: "",
            app_version: "",
        }
    }
}

impl Device<'_> {
    pub(crate) fn validate(&self) -> Result<(), SessionError> {
        if self.id.trim().is_empty() || self.id.contains('\0') || self.name.contains('\0') {
            return Err(SessionError::InvalidDevice);
        }
        Ok(())
    }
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
    pub enabled: bool,
    #[sqlx(json)]
    pub configuration: crate::user_configuration::Configuration,
    pub libraries: Vec<Uuid>,
    pub enable_content_downloading: bool,
    pub enable_video_playback_transcoding: bool,
    pub sync_play_access: SyncPlayAccess,
    pub has_password: bool,
    pub last_login: Option<String>,
    pub last_activity: Option<String>,
}

/// Read the identity, grants and most recent login or playback activity
/// from one snapshot. Recheck that the session is still valid.
pub async fn profile(pool: &PgPool, session: &Session) -> Result<Profile, SessionError> {
    directory(pool, session, Some(session.user_id), None)
        .await?
        .pop()
        .ok_or(SessionError::Unauthorized)
}

/// List accounts visible to an API session. Only administrators can see
/// accounts other than their own. An invisible or unknown target yields no rows.
///
/// # Errors
/// Rejects invalid sessions even when no account matches the filters.
pub async fn directory(
    pool: &PgPool,
    session: &Session,
    target: Option<Uuid>,
    disabled: Option<bool>,
) -> Result<Vec<Profile>, SessionError> {
    let rows = sqlx::query(
        r#"SELECT server.id AS server_id, u.id AS user_id, u.username, u.role, u.enabled,
                  COALESCE(config.settings, '{}'::jsonb) AS configuration,
                  u.enable_content_downloading, u.enable_video_playback_transcoding, u.sync_play_access,
                  ARRAY(SELECT library_id FROM library_grants WHERE user_id=u.id ORDER BY library_id) AS libraries,
                  EXISTS(SELECT FROM credentials WHERE user_id=u.id) AS has_password,
                  to_char(logins.latest AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS last_login,
                  to_char(greatest(logins.latest,
                          (SELECT max(last_seen_at) FROM playback_sessions WHERE user_id=u.id))
                          AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS last_activity
           FROM sessions s JOIN users actor ON actor.id=s.user_id
           CROSS JOIN server_identity server
           LEFT JOIN users u ON (actor.role='admin' OR u.id=actor.id)
               AND ($3::uuid IS NULL OR u.id=$3)
               AND ($4::boolean IS NULL OR u.enabled<>$4)
           LEFT JOIN user_configuration config ON config.user_id=u.id
           CROSS JOIN LATERAL (SELECT max(created_at) AS latest FROM sessions WHERE user_id=u.id) logins
           WHERE s.id=$1 AND actor.id=$2 AND actor.enabled AND NOT s.admin_browser
               AND s.revoked_at IS NULL AND s.expires_at>now()
           ORDER BY lower(u.username), u.username, u.id"#
    )
    .bind(session.id)
    .bind(session.user_id)
    .bind(target)
    .bind(disabled)
    .fetch_all(pool)
    .await?;

    // The left join preserves a valid caller with a null user ID on no match.
    if rows.is_empty() {
        return Err(SessionError::Unauthorized);
    }
    let mut profiles = Vec::with_capacity(rows.len());
    for row in rows {
        if row.try_get::<Option<Uuid>, _>("user_id")?.is_some() {
            profiles.push(Profile::from_row(&row)?);
        }
    }
    Ok(profiles)
}

/// Present the secret token to the client once and omit it from logs.
pub struct Login {
    pub session: Session,
    pub custom_device_name: Option<String>,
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
pub(crate) struct VerifiedAccount {
    pub(crate) user_id: Uuid,
    username: String,
    role: Role,
    enabled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Channel {
    Api,
    AdminBrowser,
}

impl Channel {
    // Both channels present exactly 64 bytes. The domain prefix is internal
    // and cannot be supplied in a bearer token, even with a matching device.
    fn digest(self, token: &str) -> [u8; 32] {
        match self {
            Self::Api => token_digest(token),
            Self::AdminBrowser => token_digest(&format!("gms-admin-browser-v1\0{token}")),
        }
    }
}

/// Issue an eight-hour browser session to an enabled administrator.
pub async fn authenticate_admin(
    pool: &PgPool,
    username: &str,
    password: String,
    browser_id: Uuid,
) -> Result<Login, SessionError> {
    let id = format!("gms-admin-{browser_id}");
    let device = Device {
        id: &id,
        name: "GMS Administration",
    };
    password_login(
        pool,
        username,
        password,
        device.into(),
        Channel::AdminBrowser,
    )
    .await
}

/// Replaces the account's session on this device with a new 30-day session.
///
/// # Errors
/// Rejects invalid device information, disabled accounts and invalid credentials.
pub async fn authenticate<'a>(
    pool: &PgPool,
    username: &str,
    password: String,
    client: impl Into<Client<'a>>,
) -> Result<Login, SessionError> {
    password_login(pool, username, password, client.into(), Channel::Api).await
}

async fn password_login(
    pool: &PgPool,
    username: &str,
    password: String,
    client: Client<'_>,
    channel: Channel,
) -> Result<Login, SessionError> {
    client.device.validate()?;
    for value in [client.app_name, client.app_version] {
        if value.chars().count() > 256 || value.chars().any(char::is_control) {
            return Err(SessionError::InvalidDevice);
        }
    }
    let (mut tx, account) = password_transaction(pool, username, password).await?;
    if channel == Channel::AdminBrowser && account.role != Role::Admin {
        return Err(SessionError::Forbidden);
    }
    let login = issue(
        &mut tx,
        account.user_id,
        account.username,
        account.role,
        client,
        channel,
    )
    .await?;
    tx.commit().await?;
    Ok(login)
}

/// Verify the local password and keep the enabled account and its credential
/// locked until the caller commits the login or identity link.
pub(crate) async fn password_transaction(
    pool: &PgPool,
    username: &str,
    password: String,
) -> Result<(Transaction<'static, Postgres>, VerifiedAccount), SessionError> {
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
        "SELECT c.user_id, u.username, u.role, u.enabled FROM users u JOIN credentials c ON c.user_id = u.id
         WHERE u.id = $1 AND u.login_key = gms_login_key($2)
           AND c.password_hash = $3 FOR SHARE",
    )
    .bind(user_id)
    .bind(username)
    .bind(hash)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(SessionError::Unauthorized)?;

    // Wrong passwords never reveal account status.
    if !account.enabled {
        return Err(SessionError::Forbidden);
    }
    Ok((tx, account))
}

/// Issue an API session in the caller's transaction after it has verified and
/// locked the active account and its sign-in method.
pub(crate) async fn issue_login<'a>(
    db: &mut sqlx::PgConnection,
    user_id: Uuid,
    username: String,
    role: Role,
    client: impl Into<Client<'a>>,
) -> Result<Login, SessionError> {
    issue(db, user_id, username, role, client.into(), Channel::Api).await
}

async fn issue(
    db: &mut sqlx::PgConnection,
    user_id: Uuid,
    username: String,
    role: Role,
    client: Client<'_>,
    channel: Channel,
) -> Result<Login, SessionError> {
    let Client {
        device,
        app_name,
        app_version,
    } = client;
    let browser = channel == Channel::AdminBrowser;
    let (device_id, custom_device_name): (Uuid, Option<String>) = sqlx::query_as(
        "INSERT INTO devices (user_id, external_id, name, admin_browser) VALUES ($1, $2, $3, $4)
         ON CONFLICT (user_id, external_id, admin_browser)
         DO UPDATE SET name = EXCLUDED.name
         RETURNING id, (SELECT custom_name FROM device_options WHERE external_id=$2 AND NOT $4)",
    )
    .bind(user_id)
    .bind(device.id)
    .bind(device.name)
    .bind(browser)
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
        "INSERT INTO sessions(user_id, device_id, token_digest, admin_browser, expires_at, app_name, app_version)
         VALUES ($1, $2, $3, $4, now() + CASE WHEN $4 THEN interval '8 hours' ELSE interval '30 days' END,
                 $5, $6) RETURNING id",
    )
    .bind(user_id)
    .bind(device_id)
    .bind(channel.digest(&token).as_slice())
    .bind(browser)
    .bind(app_name)
    .bind(app_version)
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
    Ok(Login {
        session,
        custom_device_name,
        token,
    })
}

fn presented_digest(
    token: &str,
    external_id: Option<&str>,
    channel: Channel,
) -> Result<[u8; 32], SessionError> {
    if token.len() != 64 || external_id.is_some_and(|id| id.contains('\0')) {
        return Err(SessionError::Unauthorized);
    }
    Ok(channel.digest(token))
}

/// Require a live browser session whose account still holds the admin role.
pub async fn resolve_admin(pool: &PgPool, token: &str) -> Result<Session, SessionError> {
    resolve_token(pool, token, None, Channel::AdminBrowser).await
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
    resolve_token(pool, token, external_id, Channel::Api).await
}

async fn resolve_token(
    pool: &PgPool,
    token: &str,
    external_id: Option<&str>,
    channel: Channel,
) -> Result<Session, SessionError> {
    let digest = presented_digest(token, external_id, channel)?;
    sqlx::query_as(
        "SELECT s.id, s.user_id, u.username, u.role, s.device_id, d.external_id, d.name AS device_name
         FROM sessions s JOIN users u ON u.id = s.user_id
         JOIN devices d ON d.id = s.device_id AND d.user_id = s.user_id
         WHERE s.token_digest = $1 AND ($2::text IS NULL OR d.external_id = $2)
           AND s.admin_browser = $3 AND (NOT s.admin_browser OR u.role = 'admin')
           AND u.enabled AND s.revoked_at IS NULL AND s.expires_at > now()",
    )
    .bind(digest.as_slice())
    .bind(external_id)
    .bind(channel == Channel::AdminBrowser)
    .fetch_optional(pool)
    .await?
    .ok_or(SessionError::Unauthorized)
}

/// Revoke only the browser session identified by this cookie.
pub async fn logout_admin(pool: &PgPool, token: &str) -> Result<(), SessionError> {
    logout_token(pool, token, None, Channel::AdminBrowser).await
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
    logout_token(pool, token, external_id, Channel::Api).await
}

async fn logout_token(
    pool: &PgPool,
    token: &str,
    external_id: Option<&str>,
    channel: Channel,
) -> Result<(), SessionError> {
    let digest = presented_digest(token, external_id, channel)?;
    let result = sqlx::query(
        "UPDATE sessions s SET revoked_at = now()
         FROM users u JOIN devices d ON d.user_id = u.id
         WHERE u.id = s.user_id AND d.id = s.device_id
           AND s.token_digest = $1 AND ($2::text IS NULL OR d.external_id = $2)
           AND s.admin_browser = $3
           AND u.enabled AND s.revoked_at IS NULL AND s.expires_at > now()",
    )
    .bind(digest.as_slice())
    .bind(external_id)
    .bind(channel == Channel::AdminBrowser)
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
    revoke_session(pool, actor, None, session_id).await
}

/// Revoke an active device session only if it belongs to the selected account.
///
/// # Errors
/// Requires an enabled administrator. A mismatched account is treated like
/// a missing, expired or previously revoked session.
pub async fn revoke_device(
    pool: &PgPool,
    actor: Uuid,
    user: Uuid,
    session_id: Uuid,
) -> Result<(), SessionError> {
    revoke_session(pool, actor, Some(user), session_id).await
}

async fn revoke_session(
    pool: &PgPool,
    actor: Uuid,
    user: Option<Uuid>,
    session_id: Uuid,
) -> Result<(), SessionError> {
    let mut tx = admin_transaction(pool, actor)
        .await
        .map_err(|error| match error {
            AccountError::Forbidden => SessionError::Forbidden,
            _ => SessionError::Unavailable,
        })?;
    let result = sqlx::query(
        "UPDATE sessions SET revoked_at = now()
         WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2)
           AND revoked_at IS NULL AND expires_at > now()",
    )
    .bind(session_id)
    .bind(user)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err(SessionError::Unauthorized);
    }
    tx.commit().await?;
    Ok(())
}
