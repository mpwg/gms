// SPDX-License-Identifier: AGPL-3.0-or-later

//! Authorize both the requested item and the concrete file, including for HEAD.

use sqlx::PgPool;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub struct Source {
    pub id: Uuid,
    pub name: String,
    pub root: String,
    pub relative_path: String,
    pub fs_device: i64,
    pub fs_inode: i64,
    pub byte_length: i64,
    pub modified_ns: i64,
    pub duration_ns: Option<i64>,
}

#[derive(sqlx::FromRow)]
pub struct Stream {
    pub file_id: Uuid,
    pub kind: String,
    pub codec: Option<String>,
    pub profile: Option<String>,
    pub language: Option<String>,
    pub name: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub channels: Option<i64>,
    pub sample_rate: Option<i64>,
    pub is_default: Option<bool>,
    pub forced: Option<bool>,
    pub original: Option<bool>,
}

pub async fn available(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    requested: Option<Uuid>,
) -> sqlx::Result<Vec<Source>> {
    sqlx::query_as(
        "SELECT f.id,e.name,r.path AS root,f.relative_path,f.fs_device,f.fs_inode,
                f.byte_length,f.modified_ns,f.duration_ns
         FROM gms_readable_libraries($1) l
         JOIN editions e ON e.library_id=l.id
         JOIN gms_active_files m ON m.edition_id=e.id
         JOIN media_files f ON f.id=m.file_id
         JOIN media_roots r ON r.id=f.root_id
         WHERE e.item_id=$2 AND ($3::uuid IS NULL OR f.id=$3)
           AND f.available AND NOT f.needs_review AND f.fs_device IS NOT NULL
         ORDER BY e.name,e.id,f.id",
    )
    .bind(actor)
    .bind(item)
    .bind(requested)
    .fetch_all(pool)
    .await
}

pub async fn streams(pool: &PgPool, actor: Uuid, files: &[Uuid]) -> sqlx::Result<Vec<Stream>> {
    sqlx::query_as(
        "SELECT t.file_id,t.kind,t.codec,t.profile,t.language,t.name,t.width,t.height,
                t.channels,t.sample_rate,t.is_default,t.forced,t.original
         FROM gms_readable_libraries($1) l
         JOIN media_files f ON f.library_id=l.id
         JOIN tracks t ON t.file_id=f.id
         WHERE f.id=ANY($2) AND f.available AND NOT f.needs_review
           AND EXISTS(SELECT FROM gms_active_files a WHERE a.file_id=f.id)
         ORDER BY t.file_id,t.number",
    )
    .bind(actor)
    .bind(files)
    .fetch_all(pool)
    .await
}
