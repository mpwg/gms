// SPDX-License-Identifier: AGPL-3.0-or-later

//! Optional time ranges on one movie or episode source, in 100 ns ticks.

use sqlx::PgPool;
use uuid::Uuid;

use crate::accounts::{AccountError, admin_transaction};

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type, serde::Serialize)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Kind {
    Unknown,
    Commercial,
    Preview,
    Recap,
    Outro,
    Intro,
}

/// One edition's timeline. One file can belong to several episodes or cuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source {
    pub item: Uuid,
    pub edition: Uuid,
    pub file: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Segment {
    pub id: Uuid,
    pub kind: Kind,
    pub start_ticks: i64,
    pub end_ticks: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("administrator access required")]
    Forbidden,
    #[error("invalid media segment or source")]
    Invalid,
    #[error("media segment storage unavailable")]
    Database,
}

impl From<AccountError> for Error {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::Forbidden => Self::Forbidden,
            _ => Self::Database,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        match error.as_database_error() {
            Some(db) if db.is_check_violation() || db.is_unique_violation() => Self::Invalid,
            _ => Self::Database,
        }
    }
}

/// Choose the default playable source before filtering. A visible item
/// without matching markers returns an empty list. Empty kinds include all.
pub async fn list(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    kinds: &[Kind],
) -> sqlx::Result<Option<Vec<Segment>>> {
    sqlx::query_scalar(
        "SELECT ARRAY(
             SELECT ROW(s.id,s.kind,s.start_ticks,s.end_ticks)
             FROM (
                 SELECT item_id,edition_id,file_id,runtime_ticks
                 FROM gms_segment_sources WHERE item_id=i.id
                 ORDER BY name,edition_id,file_id LIMIT 1
             ) source
             JOIN media_segments s USING (item_id,edition_id,file_id)
             WHERE (cardinality($3::text[])=0 OR s.kind=ANY($3))
               AND (source.runtime_ticks IS NULL OR s.end_ticks<=source.runtime_ticks)
             ORDER BY s.start_ticks,s.end_ticks,s.id
         ) FROM gms_available_items($1) i WHERE i.id=$2",
    )
    .bind(actor)
    .bind(item)
    .bind(kinds)
    .fetch_optional(pool)
    .await
}

/// Atomically replace one explicitly selected source's markers as an admin.
/// Importers supply stable IDs and pass an empty slice to clear this source.
pub async fn replace(
    pool: &PgPool,
    actor: Uuid,
    source: Source,
    segments: &[Segment],
) -> Result<(), Error> {
    let Source {
        item,
        edition,
        file,
    } = source;
    let mut tx = admin_transaction(pool, actor).await?;
    // Serialize competing imports even if this source has no markers yet.
    let runtime: Option<i64> = sqlx::query_scalar(
        "SELECT runtime_ticks FROM gms_segment_sources
         WHERE item_id=$1 AND edition_id=$2 AND file_id=$3 FOR NO KEY UPDATE",
    )
    .bind(item)
    .bind(edition)
    .bind(file)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Invalid)?;
    if runtime.is_some_and(|end| segments.iter().any(|s| s.end_ticks > end)) {
        return Err(Error::Invalid);
    }
    sqlx::query("DELETE FROM media_segments WHERE edition_id=$1 AND file_id=$2")
        .bind(edition)
        .bind(file)
        .execute(&mut *tx)
        .await?;
    let (ids, kinds, starts, ends): (Vec<_>, Vec<_>, Vec<_>, Vec<_>) = segments
        .iter()
        .map(|s| (s.id, s.kind, s.start_ticks, s.end_ticks))
        .collect();
    sqlx::query(
        "INSERT INTO media_segments(item_id,edition_id,file_id,id,kind,start_ticks,end_ticks)
         SELECT $1,$2,$3,id,kind,start_ticks,end_ticks
         FROM unnest($4::uuid[],$5::text[],$6::bigint[],$7::bigint[])
             AS s(id,kind,start_ticks,end_ticks)",
    )
    .bind(item)
    .bind(edition)
    .bind(file)
    .bind(ids)
    .bind(kinds)
    .bind(starts)
    .bind(ends)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
