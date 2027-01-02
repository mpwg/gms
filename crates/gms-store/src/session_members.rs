// SPDX-License-Identifier: AGPL-3.0-or-later

//! Additional viewers on one API login. Membership carries no grants or control rights.

use crate::{
    accounts::{AccountError, Role},
    sessions::Session,
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Lock both logins in device revocation order. Only check expiry after
/// acquiring both locks, since a concurrent logout can delay acquisition.
async fn owner(db: &mut PgConnection, actor: &Session, target: Uuid) -> Result<Uuid, AccountError> {
    sqlx::query("SELECT id FROM sessions WHERE id IN ($1,$2) ORDER BY id FOR NO KEY UPDATE")
        .bind(actor.id)
        .bind(target)
        .fetch_all(&mut *db)
        .await?;
    sqlx::query_scalar::<_, Option<Uuid>>(
        "WITH live AS (
             SELECT id, user_id, device_id FROM sessions
             WHERE id IN ($1,$4) AND NOT admin_browser AND revoked_at IS NULL
               AND expires_at>statement_timestamp()
         )
         SELECT target.user_id FROM live caller LEFT JOIN live target ON target.id=$4
         WHERE caller.id=$1 AND caller.user_id=$2 AND caller.device_id=$3",
    )
    .bind(actor.id)
    .bind(actor.user_id)
    .bind(actor.device_id)
    .bind(target)
    .fetch_optional(db)
    .await?
    .ok_or(AccountError::Forbidden)?
    .ok_or(AccountError::NotFound)
}

/// Add an additional viewer as an administrator. The session owner can
/// also remove viewers, and viewers can leave without the owner's help.
///
/// # Errors
/// Reject an unauthorized caller, inactive target or invalid addition.
pub async fn change(
    pool: &PgPool,
    actor: &Session,
    target: Uuid,
    member: Uuid,
    add: bool,
) -> Result<(), AccountError> {
    let mut tx = pool.begin().await?;
    // Match account updates: lock users by ID before locking any session.
    let enabled: Vec<(Uuid, Role)> = sqlx::query_as(
        "SELECT id, role FROM users
         WHERE enabled AND id IN ($1,$2,(SELECT user_id FROM sessions WHERE id=$3))
         ORDER BY id FOR SHARE",
    )
    .bind(actor.user_id)
    .bind(member)
    .bind(target)
    .fetch_all(&mut *tx)
    .await?;
    let role = |user| {
        enabled
            .iter()
            .find(|(id, _)| *id == user)
            .map(|&(_, role)| role)
    };
    let admin = role(actor.user_id).ok_or(AccountError::Forbidden)? == Role::Admin;
    if add && !admin {
        return Err(AccountError::Forbidden);
    }
    let owner = owner(&mut tx, actor, target).await?;
    if role(owner).is_none() {
        return Err(AccountError::NotFound);
    }
    let query = if add {
        if member == owner || role(member).is_none() {
            return Err(AccountError::Invalid);
        }
        sqlx::query(
            "INSERT INTO session_members(session_id,user_id) VALUES ($1,$2) ON CONFLICT DO NOTHING",
        )
    } else {
        if !admin && actor.user_id != owner && actor.user_id != member {
            return Err(AccountError::Forbidden);
        }
        sqlx::query("DELETE FROM session_members WHERE session_id=$1 AND user_id=$2")
    };
    query.bind(target).bind(member).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
