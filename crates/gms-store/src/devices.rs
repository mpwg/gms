// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin addresses devices by external ID, while GMS logins belong to
//! a specific account. Browser administration uses a separate channel.

use crate::{
    accounts::{AccountError, admin_transaction},
    sessions::Session,
};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
pub struct Device {
    pub external_id: String,
    pub name: String,
    pub custom_name: Option<String>,
    pub user_id: Uuid,
    pub username: String,
    pub app_name: String,
    pub app_version: String,
    pub last_activity: String,
}

#[derive(Debug, sqlx::FromRow)]
pub struct Options {
    pub id: i32,
    pub external_id: String,
    pub custom_name: Option<String>,
}

async fn require_login(db: &mut PgConnection, actor: &Session) -> Result<(), AccountError> {
    sqlx::query(
        "SELECT id FROM sessions WHERE id=$1 AND user_id=$2 AND device_id=$3
         AND NOT admin_browser AND revoked_at IS NULL AND expires_at>clock_timestamp() FOR SHARE",
    )
    .bind(actor.id)
    .bind(actor.user_id)
    .bind(actor.device_id)
    .fetch_optional(db)
    .await?
    .ok_or(AccountError::Forbidden)?;
    Ok(())
}

pub(crate) async fn admin<'a>(
    pool: &'a PgPool,
    actor: &Session,
) -> Result<Transaction<'a, Postgres>, AccountError> {
    let mut tx = admin_transaction(pool, actor.user_id).await?;
    require_login(&mut tx, actor).await?;
    Ok(tx)
}

fn validate_id(id: &str) -> Result<&str, AccountError> {
    if id.trim().is_empty() || id.contains('\0') {
        return Err(AccountError::Invalid);
    }
    Ok(id)
}

/// Return each active device once, using its most recently active login.
/// All GMS accounts have EnableAllDevices, so the user must exist but
/// does not restrict which devices the administrator can see.
pub async fn list(
    pool: &PgPool,
    actor: &Session,
    user: Option<Uuid>,
    device: Option<&str>,
) -> Result<Vec<Device>, AccountError> {
    let mut tx = admin(pool, actor).await?;
    if let Some(user) = user {
        sqlx::query("SELECT id FROM users WHERE id=$1")
            .bind(user)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AccountError::NotFound)?;
    }
    let device = device.map(validate_id).transpose()?;
    let devices = sqlx::query_as(
        r#"WITH latest AS (
               SELECT DISTINCT ON (d.external_id) d.external_id, d.name, s.user_id, u.username,
                      s.app_name, s.app_version, greatest(s.created_at, max(p.last_seen_at)) AS activity
               FROM sessions s
               JOIN devices d ON d.id=s.device_id
               JOIN users u ON u.id=s.user_id
               LEFT JOIN playback_sessions p ON p.session_id=s.id
               WHERE u.enabled AND NOT s.admin_browser AND s.revoked_at IS NULL
                 AND s.expires_at>statement_timestamp() AND ($1::text IS NULL OR d.external_id=$1)
               GROUP BY d.id, s.id, u.id
               ORDER BY d.external_id, activity DESC, s.created_at DESC, s.id
           )
           SELECT latest.*, o.custom_name,
                  to_char(activity AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS last_activity
           FROM latest LEFT JOIN device_options o USING (external_id)
           ORDER BY activity DESC, latest.external_id"#,
    )
    .bind(device)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(devices)
}

/// Read saved options independently of the current login state.
pub async fn options(
    pool: &PgPool,
    actor: &Session,
    external_id: &str,
) -> Result<Options, AccountError> {
    let mut tx = admin(pool, actor).await?;
    let external_id = validate_id(external_id)?;
    let options = sqlx::query_as(
        "SELECT id, external_id, custom_name FROM device_options WHERE external_id=$1",
    )
    .bind(external_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AccountError::NotFound)?;
    tx.commit().await?;
    Ok(options)
}

/// Clearing the administrator's label preserves the options ID and the
/// original device name supplied by the client.
pub async fn set_name(
    pool: &PgPool,
    actor: &Session,
    external_id: &str,
    custom_name: Option<&str>,
) -> Result<(), AccountError> {
    let mut tx = admin(pool, actor).await?;
    let external_id = validate_id(external_id)?;
    if custom_name
        .is_some_and(|name| name.chars().count() > 256 || name.chars().any(char::is_control))
    {
        return Err(AccountError::Invalid);
    }
    let custom_name = custom_name.map(str::trim).filter(|name| !name.is_empty());
    sqlx::query(
        "INSERT INTO device_options(external_id, custom_name) VALUES ($1,$2)
         ON CONFLICT (external_id) DO UPDATE SET custom_name=excluded.custom_name",
    )
    .bind(external_id)
    .bind(custom_name)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Revoke API sessions for one unambiguous device. Keep login history
/// and options, including the association with past playback.
pub async fn remove(pool: &PgPool, actor: &Session, external_id: &str) -> Result<(), AccountError> {
    let mut tx = admin_transaction(pool, actor.user_id).await?;
    let target = validate_id(external_id);
    // Two administrators can remove one another. Lock the actor and targets
    // in the same order, then recheck the caller before acting on the result.
    let targets: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "WITH locked AS (
             SELECT s.id, s.user_id, d.external_id
             FROM sessions s JOIN devices d ON d.id=s.device_id JOIN users u ON u.id=s.user_id
             WHERE u.enabled AND NOT s.admin_browser AND s.revoked_at IS NULL
               AND s.expires_at>clock_timestamp() AND (s.id=$1 OR d.external_id=$2)
             ORDER BY s.id FOR UPDATE OF s
         )
         SELECT id, user_id FROM locked WHERE external_id=$2",
    )
    .bind(actor.id)
    .bind(target.as_ref().ok())
    .fetch_all(&mut *tx)
    .await?;
    require_login(&mut tx, actor).await?;
    target?;
    let (_, owner) = targets.first().ok_or(AccountError::NotFound)?;
    if targets.iter().any(|(_, user)| user != owner) {
        return Err(AccountError::Invalid);
    }
    let ids: Vec<_> = targets.into_iter().map(|(id, _)| id).collect();
    sqlx::query("UPDATE sessions SET revoked_at=clock_timestamp() WHERE id=ANY($1)")
        .bind(ids)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
