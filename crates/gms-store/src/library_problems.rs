// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only assignment diagnostics for library administrators.

use crate::{accounts::AccountError, browse};
use sqlx::PgPool;
use uuid::Uuid;

pub const PAGE_SIZE: i64 = 50;

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Problem {
    pub relative_path: String,
    pub reason: Reason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Reason {
    Unassigned,
    Review,
    Withdrawn,
    PlexAmbiguous,
    RadarrHint,
    SonarrHint,
    RadarrConflict,
    SonarrConflict,
    DifferentMovies,
    DifferentSeries,
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unassigned => "No active movie or episode assignment.",
            Self::Review => "The previous assignment needs review.",
            Self::Withdrawn => "The media manager withdrew this file.",
            Self::PlexAmbiguous => "Plex suggests more than one movie for this file.",
            Self::RadarrHint => "A Plex hint conflicts with the active Radarr movie assignment.",
            Self::SonarrHint => "A Plex hint conflicts with the active Sonarr episode assignments.",
            Self::RadarrConflict => {
                "Another movie assignment conflicts with the Radarr assignment."
            }
            Self::SonarrConflict => {
                "Another series assignment conflicts with the Sonarr assignment."
            }
            Self::DifferentMovies => "The same file is assigned to different movies.",
            Self::DifferentSeries => "The same file is assigned to episodes of different series.",
        })
    }
}

/// Report one reason per available file from persisted evidence only.
/// Check the administrator, count and page in a single read-only snapshot.
pub async fn page(
    pool: &PgPool,
    actor: Uuid,
    library: Uuid,
    offset: i64,
) -> Result<browse::Page<Problem>, AccountError> {
    if offset < 0 {
        return Err(AccountError::Invalid);
    }
    // Count distinct movies or *series* for linked files. Compare Plex
    // hints against the complete set of managed episodes on a shared file.
    let (id, total, items) = sqlx::query_as::<_, (Option<Uuid>, i64, Vec<Problem>)>(
        "WITH scope AS (
             SELECT l.id,l.kind FROM users u LEFT JOIN libraries l ON l.id=$2
             WHERE u.id=$1 AND u.enabled AND u.role='admin'
         ), links AS (
             SELECT a.file_id,count(DISTINCT coalesce(season.parent_id,i.id)) AS titles,
                    array_agg(m.item_id) FILTER (WHERE m.item_id IS NOT NULL) AS managed
             FROM gms_active_files a
             JOIN editions e ON e.id=a.edition_id
             JOIN items i ON i.id=e.item_id
             LEFT JOIN items season ON season.id=i.parent_id
             LEFT JOIN managed_sources m USING (edition_id,file_id)
             WHERE a.library_id=$2 GROUP BY a.file_id
         ), hints AS (
             SELECT file_id,array_agg(item_id) AS items
             FROM plex_file_hints WHERE library_id=$2 GROUP BY file_id
         ), reports AS (
             SELECT f.id,f.relative_path,
                    CASE
                      WHEN a.titles>1 AND a.managed IS NOT NULL THEN
                        CASE WHEN s.kind='movies' THEN 'radarr_conflict' ELSE 'sonarr_conflict' END
                      WHEN NOT (h.items <@ a.managed) THEN
                        CASE WHEN s.kind='movies' THEN 'radarr_hint' ELSE 'sonarr_hint' END
                      WHEN a.titles>1 THEN
                        CASE WHEN s.kind='movies' THEN 'different_movies' ELSE 'different_series' END
                      WHEN a.file_id IS NULL AND old.file_id IS NOT NULL THEN 'withdrawn'
                      WHEN a.file_id IS NULL AND s.kind='movies' AND cardinality(h.items)>1 THEN 'plex_ambiguous'
                      WHEN a.file_id IS NULL AND prev.file_id IS NULL THEN 'unassigned'
                      WHEN f.needs_review OR a.file_id IS NULL THEN 'review'
                    END AS reason
             FROM scope s JOIN media_files f ON f.library_id=s.id AND f.available
             LEFT JOIN links a ON a.file_id=f.id
             LEFT JOIN hints h ON h.file_id=f.id
             LEFT JOIN managed_file_history old ON old.file_id=f.id
             LEFT JOIN unmanaged_assignments prev ON prev.file_id=f.id
         ), problems AS (
             SELECT * FROM reports WHERE reason IS NOT NULL
         )
         SELECT id,(SELECT count(*) FROM problems),
                ARRAY(SELECT ROW(relative_path,reason) FROM problems
                      ORDER BY relative_path,id LIMIT $3 OFFSET $4)
         FROM scope",
    )
    .bind(actor)
    .bind(library)
    .bind(PAGE_SIZE)
    .bind(offset)
    .fetch_optional(pool)
    .await?
    .ok_or(AccountError::Forbidden)?;
    id.ok_or(AccountError::NotFound)?;
    Ok(browse::Page { items, total })
}
