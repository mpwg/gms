// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only access checks for synchronized playback.

use crate::policy::SyncPlayAccess;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
pub struct Participant {
    pub id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub access: SyncPlayAccess,
    pub queue_allowed: bool,
}

#[derive(serde::Serialize)]
pub struct Audience<'a> {
    pub logins: &'a [Uuid],
    pub items: &'a [Uuid],
}

/// Refresh disjoint sets of logins in one snapshot. Keep the queue check
/// separate from account eligibility so an evicted viewer can join another
/// group without having to reconnect.
pub async fn audiences(pool: &PgPool, groups: &[Audience<'_>]) -> sqlx::Result<Vec<Participant>> {
    sqlx::query_as(
        "SELECT s.id, s.user_id, u.username, u.sync_play_access AS access,
                (cardinality(g.items) = 0 OR NOT EXISTS (
                     SELECT unnest(g.items)
                     EXCEPT
                     SELECT id FROM gms_available_items(s.user_id) WHERE id = ANY(g.items)
                )) AS queue_allowed
         FROM jsonb_to_recordset($1) AS g(logins uuid[], items uuid[])
         JOIN sessions s ON s.id=ANY(g.logins)
         JOIN users u ON u.id=s.user_id
         WHERE u.enabled AND u.sync_play_access<>'None'
           AND NOT s.admin_browser AND s.revoked_at IS NULL AND s.expires_at>statement_timestamp()",
    )
    .bind(sqlx::types::Json(groups))
    .fetch_all(pool)
    .await
}

/// Return only live API logins that can join and see the entire queue.
pub async fn participants(
    pool: &PgPool,
    logins: &[Uuid],
    items: &[Uuid],
) -> sqlx::Result<Vec<Participant>> {
    let mut rows = audiences(pool, &[Audience { logins, items }]).await?;
    rows.retain(|row| row.queue_allowed);
    Ok(rows)
}

/// Return the seek limit for the readable catalog edition in 100 ns ticks.
/// A missing or sub-tick duration leaves the limit unknown.
pub async fn duration_ticks(pool: &PgPool, actor: Uuid, item: Uuid) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar(
        "SELECT video.runtime_ticks
         FROM items i JOIN gms_readable_libraries($1) l ON l.id=i.library_id
         CROSS JOIN LATERAL gms_video_summary(i.id,i.library_id) video
         WHERE i.id=$2 AND i.kind IN ('movie','episode') AND video.runtime_ticks>0",
    )
    .bind(actor)
    .bind(item)
    .fetch_optional(pool)
    .await
}
