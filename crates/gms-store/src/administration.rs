// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only account data for the browser administration forms.

use crate::{
    accounts::{AccountError, Role, admin_transaction},
    limits::Limits,
    overview::Library,
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct User {
    pub id: Uuid,
    pub username: String,
    pub role: Role,
    pub enabled: bool,
    pub has_password: bool,
    /// UTC expiration of a live activation link, including password resets.
    pub invitation_expires: Option<String>,
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Detail {
    #[sqlx(flatten)]
    pub user: User,
    /// An absent preference leaves the language to each library.
    pub language: Option<String>,
    #[sqlx(flatten)]
    pub limits: Limits,
    pub libraries: Vec<Library>,
    /// Explicit grants only. An administrator's implicit access is separate.
    pub grants: Vec<Uuid>,
    pub devices: Vec<Device>,
}

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Device {
    /// Revocation handle, independent of the client device ID and bearer token.
    pub session_id: Uuid,
    pub name: String,
    pub admin_browser: bool,
    pub created_at: String,
}

/// List accounts in normalized login order, including disabled accounts.
pub async fn list(pool: &PgPool, actor: Uuid) -> Result<Vec<User>, AccountError> {
    let mut tx = admin_transaction(pool, actor).await?;
    let users = sqlx::query_as(
        r#"SELECT u.id, u.username, u.role, u.enabled, c.user_id IS NOT NULL AS has_password,
                  to_char(a.expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS invitation_expires
           FROM users u
           LEFT JOIN credentials c ON c.user_id = u.id
           LEFT JOIN activation_tokens a ON a.user_id = u.id AND u.enabled AND a.expires_at > statement_timestamp()
           ORDER BY u.login_key"#,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(users)
}

/// Read the target's form values and live sessions from a single snapshot.
pub async fn detail(pool: &PgPool, actor: Uuid, target: Uuid) -> Result<Detail, AccountError> {
    let mut tx = admin_transaction(pool, actor).await?;
    let detail = sqlx::query_as(
        r#"SELECT u.id, u.username, u.role, u.enabled, c.user_id IS NOT NULL AS has_password,
                  to_char(a.expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS invitation_expires,
                  p.language, u.max_streams, u.remote_bitrate,
                  ARRAY(SELECT ROW(id, name, kind) FROM libraries ORDER BY lower(name), id) AS libraries,
                  ARRAY(SELECT library_id FROM library_grants WHERE user_id = u.id ORDER BY library_id) AS grants,
                  ARRAY(SELECT ROW(s.id, d.name, s.admin_browser,
                              to_char(s.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'))
                        FROM sessions s JOIN devices d ON d.id = s.device_id AND d.user_id = s.user_id
                        WHERE s.user_id = u.id AND u.enabled AND (NOT s.admin_browser OR u.role = 'admin')
                          AND s.revoked_at IS NULL AND s.expires_at > statement_timestamp()
                        ORDER BY s.created_at DESC, s.id) AS devices
           FROM users u
           LEFT JOIN credentials c ON c.user_id = u.id
           LEFT JOIN activation_tokens a ON a.user_id = u.id AND u.enabled AND a.expires_at > statement_timestamp()
           LEFT JOIN metadata_preferences p ON p.user_id = u.id
           WHERE u.id = $1"#,
    )
    .bind(target)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AccountError::NotFound)?;
    tx.commit().await?;
    Ok(detail)
}
