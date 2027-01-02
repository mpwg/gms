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
}

/// Return each selected live API login that can join and see the entire queue.
/// Read permissions and catalog availability in the same snapshot.
pub async fn participants(
    pool: &PgPool,
    logins: &[Uuid],
    items: &[Uuid],
) -> sqlx::Result<Vec<Participant>> {
    sqlx::query_as(
        "SELECT s.id, s.user_id, u.username, u.sync_play_access AS access
         FROM sessions s JOIN users u ON u.id=s.user_id
         WHERE s.id=ANY($1) AND u.enabled AND u.sync_play_access<>'None'
           AND NOT s.admin_browser AND s.revoked_at IS NULL AND s.expires_at>statement_timestamp()
           AND (cardinality($2::uuid[])=0 OR NOT EXISTS (
               SELECT unnest($2)
               EXCEPT
               SELECT id FROM gms_available_items(s.user_id) WHERE id=ANY($2)
           ))",
    )
    .bind(logins)
    .bind(items)
    .fetch_all(pool)
    .await
}
