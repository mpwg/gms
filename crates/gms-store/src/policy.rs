// SPDX-License-Identifier: AGPL-3.0-or-later

//! Administrative changes to an account and its library grants.

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::accounts::{AccountError, Role, admin_transaction};

/// Jellyfin's SyncPlayUserAccessType, stored using the wire names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, sqlx::Type)]
#[sqlx(type_name = "text")]
pub enum SyncPlayAccess {
    CreateAndJoinGroups,
    JoinGroups,
    None,
}

#[derive(Debug, Default)]
pub struct Update {
    pub role: Option<Role>,
    pub enabled: Option<bool>,
    pub enable_content_downloading: Option<bool>,
    /// Account permission only. Server restrictions and codec availability still apply.
    pub enable_video_playback_transcoding: Option<bool>,
    pub sync_play_access: Option<SyncPlayAccess>,
    /// Omit this to preserve the account's existing grants.
    pub grants: Option<Grants>,
}

#[derive(Debug, Default)]
pub struct Grants {
    /// Include every library present at this update. Future libraries require
    /// another explicit grant.
    pub all_current: bool,
    pub ids: Vec<Uuid>,
}

/// Apply all changes in one transaction. The actor comes from the authenticated session.
///
/// # Errors
/// Rejects non-administrators, self-lockout, unknown accounts and invalid grants.
pub async fn update(
    pool: &PgPool,
    actor: Uuid,
    target: Uuid,
    changes: Update,
) -> Result<(), AccountError> {
    let mut tx = admin_transaction(pool, actor).await?;
    if actor == target && (changes.role == Some(Role::User) || changes.enabled == Some(false)) {
        return Err(AccountError::Forbidden);
    }
    if changes.role.is_none()
        && changes.enabled.is_none()
        && changes.enable_content_downloading.is_none()
        && changes.enable_video_playback_transcoding.is_none()
        && changes.sync_play_access.is_none()
        && changes.grants.is_none()
    {
        return Err(AccountError::Invalid);
    }

    let updated = sqlx::query(
        "UPDATE users SET role = coalesce($2, role), enabled = coalesce($3, enabled),
             enable_content_downloading = coalesce($4, enable_content_downloading),
             enable_video_playback_transcoding = coalesce($5, enable_video_playback_transcoding),
             sync_play_access = coalesce($6, sync_play_access)
         WHERE id = $1",
    )
    .bind(target)
    .bind(changes.role)
    .bind(changes.enabled)
    .bind(changes.enable_content_downloading)
    .bind(changes.enable_video_playback_transcoding)
    .bind(changes.sync_play_access)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AccountError::NotFound);
    }
    // Disabling an account ends every session. Demotion ends only browser
    // sessions, even if a later policy restores the administrator role.
    let disabled = changes.enabled == Some(false);
    if disabled || changes.role == Some(Role::User) {
        sqlx::query(
            "UPDATE sessions SET revoked_at=now()
             WHERE user_id=$1 AND revoked_at IS NULL AND ($2 OR admin_browser)",
        )
        .bind(target)
        .bind(disabled)
        .execute(&mut *tx)
        .await?;
    }
    if let Some(grants) = changes.grants {
        sqlx::query("DELETE FROM library_grants WHERE user_id=$1")
            .bind(target)
            .execute(&mut *tx)
            .await?;
        // Keep all supplied IDs in the insert. A stale ID must fail its foreign
        // key and roll back the entire policy, even for an all-folders request.
        sqlx::query(
            "INSERT INTO library_grants(user_id, library_id)
             SELECT $1, unnest($2::uuid[]) UNION SELECT $1, id FROM libraries WHERE $3",
        )
        .bind(target)
        .bind(grants.ids)
        .bind(grants.all_current)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            if error
                .as_database_error()
                .is_some_and(|db| db.is_foreign_key_violation())
            {
                AccountError::Invalid
            } else {
                AccountError::Database(error)
            }
        })?;
    }
    tx.commit().await?;
    Ok(())
}
