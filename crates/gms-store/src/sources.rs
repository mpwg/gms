// SPDX-License-Identifier: AGPL-3.0-or-later

//! Authorize both the requested item and the concrete file, including for HEAD.

use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone, sqlx::FromRow)]
pub struct Source {
    pub id: Uuid,
    pub edition_id: Uuid,
    /// Account permission read in the same snapshot as the library grant.
    pub can_download: bool,
    pub has_parts: bool,
    pub has_subtitle_uploads: bool,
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
    /// Matroska TrackNumber or MP4 track ID, distinct from the stream index.
    pub number: i64,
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
    selected(pool, actor, item, requested, true).await
}

/// A player can select a continuation only after checking the whole
/// sequence against the current rate ceiling.
pub async fn primary(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    requested: Option<Uuid>,
) -> sqlx::Result<Vec<Source>> {
    selected(pool, actor, item, requested, false).await
}

async fn selected(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    requested: Option<Uuid>,
    include_part: bool,
) -> sqlx::Result<Vec<Source>> {
    sqlx::query_as(
        "SELECT f.id,e.id AS edition_id,e.name,r.path AS root,f.relative_path,f.fs_device,f.fs_inode,
                f.byte_length,f.modified_ns,f.duration_ns,
                (SELECT enable_content_downloading FROM users WHERE id=$1) AS can_download,
                EXISTS(SELECT FROM gms_additional_parts p
                       WHERE p.edition_id=e.id AND p.primary_file_id=f.id) AS has_parts,
                EXISTS(SELECT FROM subtitle_uploads u
                       WHERE u.file_id=f.id AND u.edition_id=e.id AND u.item_id=$2) AS has_subtitle_uploads
         FROM gms_readable_libraries($1) l
         JOIN editions e ON e.library_id=l.id
         JOIN gms_active_files m ON m.edition_id=e.id
         JOIN media_files f ON f.id=m.file_id
         JOIN media_roots r ON r.id=f.root_id
         WHERE e.item_id=$2 AND ($3::uuid IS NULL OR f.id=$3)
           AND (NOT EXISTS (SELECT FROM gms_additional_parts p WHERE p.file_id=f.id)
                OR ($4 AND $3 IS NOT NULL AND EXISTS (
                    SELECT FROM gms_playable_parts($1,$2) p WHERE p.file_id=f.id
                )))
           AND f.available AND NOT f.needs_review AND f.fs_device IS NOT NULL
         ORDER BY e.name,e.id,f.id",
    )
    .bind(actor)
    .bind(item)
    .bind(requested)
    .bind(include_part)
    .fetch_all(pool)
    .await
}

/// Read the consecutive additional files in playback order, in one snapshot.
pub async fn continuations(
    pool: &PgPool,
    actor: Uuid,
    movie: Uuid,
    first: Uuid,
) -> sqlx::Result<Vec<Source>> {
    sqlx::query_as(
        "SELECT f.id,a.edition_id,p.name,r.path AS root,f.relative_path,f.fs_device,f.fs_inode,
                f.byte_length,f.modified_ns,f.duration_ns,
                (SELECT enable_content_downloading FROM users WHERE id=$1) AS can_download,
                false AS has_parts, false AS has_subtitle_uploads
         FROM gms_playable_parts($1,$2) p
         JOIN gms_additional_parts a ON a.file_id=p.file_id AND a.primary_file_id=$3
         JOIN media_files f ON f.id=p.file_id
         JOIN media_roots r ON r.id=f.root_id
         ORDER BY p.position",
    )
    .bind(actor)
    .bind(movie)
    .bind(first)
    .fetch_all(pool)
    .await
}

pub async fn streams(pool: &PgPool, actor: Uuid, files: &[Uuid]) -> sqlx::Result<Vec<Stream>> {
    sqlx::query_as(
        "SELECT t.file_id,t.number,t.kind,t.codec,t.profile,t.language,t.name,t.width,t.height,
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

/// Assign new external stream indices after existing tracks. A per-file
/// lock serializes discoveries by concurrent clients. Return indices in
/// input order, including for previously discovered names.
pub async fn subtitle_indices(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    file: Uuid,
    names: &[String],
) -> sqlx::Result<Vec<i32>> {
    let mut tx = pool.begin().await?;
    let relative: String = sqlx::query_scalar(
        "SELECT f.relative_path FROM gms_readable_libraries($1) l
         JOIN editions e ON e.library_id=l.id
         JOIN gms_active_files a ON a.edition_id=e.id
         JOIN media_files f ON f.id=a.file_id
         WHERE e.item_id=$2 AND f.id=$3 AND f.available AND NOT f.needs_review
           AND f.fs_device IS NOT NULL FOR NO KEY UPDATE OF f",
    )
    .bind(actor)
    .bind(item)
    .bind(file)
    .fetch_one(&mut *tx)
    .await?;
    let media = relative
        .rsplit('/')
        .next()
        .ok_or(sqlx::Error::RowNotFound)?;
    if names
        .iter()
        .any(|name| gms_media::subtitle::sidecar(media, name).is_none())
    {
        return Err(sqlx::Error::RowNotFound);
    }
    sqlx::query(
        "WITH missing AS (
           SELECT name,min(ord) AS position FROM unnest($2::text[]) WITH ORDINALITY AS t(name,ord)
           WHERE NOT EXISTS (SELECT FROM subtitle_indices s WHERE s.file_id=$1 AND s.name=t.name)
           GROUP BY name
         ), base AS (
           SELECT greatest((SELECT count(*) FROM tracks WHERE file_id=$1),
                           (SELECT max(stream_index)::bigint+1 FROM subtitle_indices WHERE file_id=$1)) AS start
         )
         INSERT INTO subtitle_indices(file_id,name,stream_index)
         SELECT $1,name,start+row_number() OVER (ORDER BY position)-1 FROM missing CROSS JOIN base"
    ).bind(file).bind(names).execute(&mut *tx).await?;
    let indices = sqlx::query_scalar(
        "SELECT s.stream_index FROM unnest($2::text[]) WITH ORDINALITY AS t(name,ord)
         JOIN subtitle_indices s ON s.file_id=$1 AND s.name=t.name ORDER BY t.ord",
    )
    .bind(file)
    .bind(names)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(indices)
}

/// Resolve the stored basename only for the current authorized source.
/// The filesystem reader must verify it is still an unambiguous sidecar.
pub async fn subtitle_name(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    file: Uuid,
    index: i32,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT s.name FROM gms_readable_libraries($1) l
         JOIN editions e ON e.library_id=l.id
         JOIN gms_active_files a ON a.edition_id=e.id
         JOIN media_files f ON f.id=a.file_id
         JOIN subtitle_indices s ON s.file_id=f.id
         WHERE e.item_id=$2 AND f.id=$3 AND f.available AND NOT f.needs_review
           AND f.fs_device IS NOT NULL AND s.stream_index=$4",
    )
    .bind(actor)
    .bind(item)
    .bind(file)
    .bind(index)
    .fetch_optional(pool)
    .await
}
