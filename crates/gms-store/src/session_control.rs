// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only checks for remote playback commands and socket heartbeats.

use crate::{
    accounts::Role,
    sessions::{Session, SessionError},
};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Caller {
    role: Role,
    target_user: Option<Uuid>,
}

// Read both logins at the same instant. The left join preserves a valid
// caller when the target is inactive or the heartbeat needs no target.
async fn caller(
    pool: &PgPool,
    actor: &Session,
    target: Option<Uuid>,
) -> Result<Option<Caller>, SessionError> {
    Ok(sqlx::query_as(
        "WITH live AS (
             SELECT s.id, s.user_id, s.device_id, u.role
             FROM sessions s JOIN users u ON u.id=s.user_id
             WHERE s.id IN ($1,$4) AND u.enabled AND NOT s.admin_browser
               AND s.revoked_at IS NULL AND s.expires_at>statement_timestamp()
         )
         SELECT actor.role, target.user_id AS target_user
         FROM live actor LEFT JOIN live target ON target.id=$4
         WHERE actor.id=$1 AND actor.user_id=$2 AND actor.device_id=$3",
    )
    .bind(actor.id)
    .bind(actor.user_id)
    .bind(actor.device_id)
    .bind(target)
    .fetch_optional(pool)
    .await?)
}

/// Return false if the specified API login is missing or inactive.
///
/// # Errors
/// Reject an invalid caller or a non-administrator targeting another account.
pub async fn authorize(pool: &PgPool, actor: &Session, target: Uuid) -> Result<bool, SessionError> {
    let caller = caller(pool, actor, Some(target))
        .await?
        .ok_or(SessionError::Unauthorized)?;
    match caller.target_user {
        None => Ok(false),
        Some(user) if user == actor.user_id || caller.role == Role::Admin => Ok(true),
        Some(_) => Err(SessionError::Forbidden),
    }
}

/// Check that the exact API login bound to the socket is still active.
pub async fn connected(pool: &PgPool, session: &Session) -> Result<bool, SessionError> {
    Ok(caller(pool, session, None).await?.is_some())
}
