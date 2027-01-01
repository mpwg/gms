// SPDX-License-Identifier: AGPL-3.0-or-later

//! Administrative overview without media locations or credentials.

use crate::accounts::AccountError;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
pub struct Overview {
    /// Includes disabled accounts.
    pub users: i64,
    /// Total before limiting the list to the 50 most recently active slots.
    pub active_streams: i64,
    pub streams: Vec<Stream>,
    pub libraries: Vec<Library>,
    /// Up to 50 most recent reports, at most one per root.
    pub incidents: Vec<Incident>,
}

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Stream {
    pub username: String,
    pub device: String,
    pub title: String,
    pub library: String,
    pub play_session_id: Option<Uuid>,
}

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Library {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Incident {
    pub library: String,
    pub rejected_containers: i64,
    pub symbolic_links: i64,
    pub recorded_at: String,
    /// A clean retry advances the root's generation but keeps the last report.
    pub current: bool,
}

/// Check the administrator and read the overview in one snapshot without
/// waiting for an ongoing scan to release its account lock.
pub async fn load(pool: &PgPool, actor: Uuid) -> Result<Overview, AccountError> {
    // Mirror slots::prune at a single instant. Progress writers can be
    // superseded while a GET still holds a live lease, or absent entirely.
    sqlx::query_as(
        r#"WITH active AS (
             SELECT p.id, p.expires_at, u.username, d.name AS device, i.name AS title,
                    l.name AS library, p.play_session_id
             FROM playback_slots p
             JOIN sessions s ON s.id = p.session_id AND s.user_id = p.user_id
             JOIN devices d ON d.id = s.device_id AND d.user_id = s.user_id
             JOIN users u ON u.id = p.user_id
             JOIN gms_active_files a ON a.edition_id = p.edition_id AND a.file_id = p.file_id
             JOIN gms_readable_libraries(p.user_id) l ON l.id = a.library_id
             JOIN media_files f ON f.id = a.file_id
             JOIN items i ON i.id = p.item_id
             WHERE p.expires_at > statement_timestamp() AND s.expires_at > statement_timestamp()
               AND s.revoked_at IS NULL AND f.available AND NOT f.needs_review
           )
           SELECT (SELECT count(*) FROM users) AS users,
                  (SELECT count(*) FROM active) AS active_streams,
                  ARRAY(SELECT ROW(username, device, title, library, play_session_id)
                        FROM active ORDER BY expires_at DESC, id LIMIT 50) AS streams,
                  ARRAY(SELECT ROW(id, name, kind)
                        FROM libraries ORDER BY lower(name), id) AS libraries,
                  ARRAY(SELECT ROW(l.name, s.rejected_containers, s.symbolic_links,
                              to_char(s.recorded_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
                              s.generation = r.scan_generation)
                        FROM scan_incidents s
                        JOIN media_roots r ON r.id = s.root_id
                        JOIN libraries l ON l.id = r.library_id
                        ORDER BY s.recorded_at DESC, s.root_id LIMIT 50) AS incidents
           WHERE EXISTS (SELECT FROM users WHERE id=$1 AND enabled AND role='admin')"#,
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?
    .ok_or(AccountError::Forbidden)
}
