// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only checks for remote playback commands and socket heartbeats.

use crate::{
    accounts::Role,
    sessions::{Session, SessionError},
};
use sqlx::PgPool;
use uuid::Uuid;

/// Catalog items named by a command and the optional primary file to play.
#[derive(Clone, Debug, Default)]
pub struct Media {
    pub items: Vec<Uuid>,
    pub source: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct Caller {
    role: Role,
    target_user: Option<Uuid>,
    visible: bool,
}

// Read both logins at the same instant. The left join preserves a valid
// caller when the target is inactive or the heartbeat needs no target.
// EXCEPT finds any requested ID missing from the shared catalog, even
// when a playlist repeats other IDs.
async fn caller(
    pool: &PgPool,
    actor: &Session,
    target: Option<Uuid>,
    media: &Media,
) -> Result<Option<Caller>, SessionError> {
    Ok(sqlx::query_as(
        "WITH live AS (
             SELECT s.id, s.user_id, s.device_id, u.role
             FROM sessions s JOIN users u ON u.id=s.user_id
             WHERE s.id IN ($1,$4) AND u.enabled AND NOT s.admin_browser
               AND s.revoked_at IS NULL AND s.expires_at>statement_timestamp()
         )
         SELECT actor.role, target.user_id AS target_user,
                CASE WHEN cardinality($5::uuid[])=0 THEN $6::uuid IS NULL
                ELSE NOT EXISTS (
                    SELECT unnest($5)
                    EXCEPT
                    SELECT i.id FROM gms_available_items(actor.user_id) i
                    JOIN gms_available_items(target.user_id) t USING (id)
                    WHERE i.id=ANY($5) AND t.id=ANY($5)
                ) AND ($6 IS NULL OR EXISTS (
                    SELECT FROM editions e
                    JOIN gms_primary_files p ON p.edition_id=e.id
                    JOIN media_files f ON f.id=p.file_id
                    WHERE e.item_id=ANY($5) AND f.id=$6 AND f.available AND NOT f.needs_review
                )) END AS visible
         FROM live actor LEFT JOIN live target ON target.id=$4
         WHERE actor.id=$1 AND actor.user_id=$2 AND actor.device_id=$3",
    )
    .bind(actor.id)
    .bind(actor.user_id)
    .bind(actor.device_id)
    .bind(target)
    .bind(&media.items)
    .bind(media.source)
    .fetch_optional(pool)
    .await?)
}

/// Return false if the specified API login is missing or inactive.
///
/// # Errors
/// Reject an invalid caller or a non-administrator targeting another account.
pub async fn authorize(pool: &PgPool, actor: &Session, target: Uuid) -> Result<bool, SessionError> {
    authorize_media(pool, actor, target, &Media::default()).await
}

/// Check the command and its media in one snapshot. Return false for an
/// inactive target, a hidden item or a source outside the requested items.
///
/// # Errors
/// Apply the same caller and cross-account checks as [`authorize`].
pub async fn authorize_media(
    pool: &PgPool,
    actor: &Session,
    target: Uuid,
    media: &Media,
) -> Result<bool, SessionError> {
    let caller = caller(pool, actor, Some(target), media)
        .await?
        .ok_or(SessionError::Unauthorized)?;
    match caller.target_user {
        None => Ok(false),
        Some(user) if user == actor.user_id || caller.role == Role::Admin => Ok(caller.visible),
        Some(_) => Err(SessionError::Forbidden),
    }
}

/// Check that the exact API login bound to the socket is still active.
pub async fn connected(pool: &PgPool, session: &Session) -> Result<bool, SessionError> {
    Ok(caller(pool, session, None, &Media::default())
        .await?
        .is_some())
}
