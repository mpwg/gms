// SPDX-License-Identifier: AGPL-3.0-or-later

//! Video stream metadata for explicitly authorized application catalogs.

use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
pub struct Video {
    pub item_id: Uuid,
    pub file_id: Uuid,
    pub index: i32,
    pub codec: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub container: Option<String>,
}

/// Return the enabled video streams of an authenticated key's requested
/// movies and episodes, in first-request order, then by file and index.
pub async fn sources(pool: &PgPool, key: i64, items: &[Uuid]) -> sqlx::Result<Vec<Video>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    // Collapse duplicate requests and edition links per item, so two
    // episodes sharing one file remain distinct. Number the entire file's
    // track list before filtering out non-video and disabled tracks.
    sqlx::query_as(
        r#"WITH files AS (
             SELECT e.item_id, a.file_id, min(r.ordinal) AS position
             FROM unnest($2::uuid[]) WITH ORDINALITY AS r(id,ordinal)
             JOIN editions e ON e.item_id=r.id
             JOIN catalog_key_grants g ON g.library_id=e.library_id AND g.key_id=$1
             JOIN gms_primary_files a ON a.edition_id=e.id
             GROUP BY e.item_id, a.file_id
         )
         SELECT f.item_id, f.file_id, t.index, t.codec,
                CASE WHEN t.width BETWEEN 1 AND 2147483647 THEN t.width::integer END AS width,
                CASE WHEN t.height BETWEEN 1 AND 2147483647 THEN t.height::integer END AS height,
                CASE gms_resume_container(m.relative_path)
                    WHEN 'mkv' THEN 'mkv'
                    WHEN 'mov,mp4,m4a,3gp,3g2,mj2' THEN 'mp4'
                END AS container
         FROM files f
         JOIN media_files m ON m.id=f.file_id AND m.available AND NOT m.needs_review
         CROSS JOIN LATERAL (
             SELECT (row_number() OVER (ORDER BY number) - 1)::integer AS index,
                    kind, enabled, codec, width, height
             FROM tracks WHERE file_id=f.file_id
         ) t
         WHERE t.kind='video' AND t.enabled IS NOT FALSE
         ORDER BY f.position, f.file_id, t.index"#,
    )
    .bind(key)
    .bind(items)
    .fetch_all(pool)
    .await
}
