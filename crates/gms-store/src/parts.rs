// SPDX-License-Identifier: AGPL-3.0-or-later

//! Explicitly ordered continuations of a movie's first file within one cut.

use sqlx::PgPool;
use uuid::Uuid;

use crate::accounts::{AccountError, admin_transaction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Primary {
    pub item: Uuid,
    pub edition: Uuid,
    pub file: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Part {
    pub file: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("administrator access required")]
    Forbidden,
    #[error("invalid movie source or continuation")]
    Invalid,
    #[error("additional parts storage unavailable")]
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

/// Return the consecutive playable parts of the default cut. A visible
/// item with no continuations has an empty list. Hidden items return None.
pub async fn list(pool: &PgPool, actor: Uuid, item: Uuid) -> sqlx::Result<Option<Vec<Part>>> {
    sqlx::query_scalar(
        "SELECT ARRAY(
            SELECT ROW(p.file_id,p.name) FROM gms_playable_parts($1,i.id) p ORDER BY p.position
         ) FROM gms_available_items($1) i WHERE i.id=$2",
    )
    .bind(actor)
    .bind(item)
    .fetch_optional(pool)
    .await
}

/// A file ID identifies a continuation only while it appears in the viewer's list.
pub async fn resolve(pool: &PgPool, actor: Uuid, part: Uuid) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT p.item_id FROM gms_additional_parts p
         WHERE p.file_id=$2 AND EXISTS (
             SELECT FROM gms_playable_parts($1,p.item_id) a WHERE a.file_id=p.file_id
         )",
    )
    .bind(actor)
    .bind(part)
    .fetch_optional(pool)
    .await
}

/// Atomically import an ordered sequence as an administrator. Every file
/// must already be linked to the cut. Omitting a part retires its edition
/// link. Pass an empty slice to retire all continuations. To restore one,
/// the catalog importer must explicitly reactivate its link before import.
pub async fn replace(
    pool: &PgPool,
    actor: Uuid,
    primary: Primary,
    additional: &[Part],
) -> Result<(), Error> {
    let Primary {
        item,
        edition,
        file,
    } = primary;
    let mut tx = admin_transaction(pool, actor).await?;
    if additional
        .iter()
        .any(|part| part.name.trim().is_empty() || part.name.contains('\0'))
    {
        return Err(Error::Invalid);
    }
    let (files, names): (Vec<_>, Vec<_>) = additional
        .iter()
        .map(|part| (part.file, part.name.as_str()))
        .unzip();
    // Lock the cut, its links and scanned originals through the replacement.
    // A repeated file, including the primary, can match only one row.
    let originals = sqlx::query(
        "SELECT file_id FROM gms_part_sources
         WHERE item_id=$1 AND edition_id=$2 AND unambiguous
           AND (file_id=$3 OR (file_id=ANY($4) AND free_video_id))
         ORDER BY file_id FOR UPDATE",
    )
    .bind(item)
    .bind(edition)
    .bind(file)
    .bind(&files)
    .fetch_all(&mut *tx)
    .await?;
    if originals.len() != 1 + files.len() {
        return Err(Error::Invalid);
    }
    // An imported sequence is flat. No file may have both roles.
    let conflict: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM gms_additional_parts
                       WHERE file_id=$1 OR primary_file_id=ANY($2))",
    )
    .bind(file)
    .bind(&files)
    .fetch_one(&mut *tx)
    .await?;
    if conflict {
        return Err(Error::Invalid);
    }
    // Keep retained links active through reordering. An omitted continuation
    // must not enter the movie's ordinary source list when its mapping goes.
    sqlx::query(
        "WITH removed AS (
             DELETE FROM gms_additional_parts WHERE edition_id=$1 AND primary_file_id=$2
             RETURNING file_id
         )
         UPDATE edition_files f SET retired=true FROM removed r
         WHERE f.edition_id=$1 AND f.file_id=r.file_id AND NOT f.retired
           AND NOT (r.file_id=ANY($3))",
    )
    .bind(edition)
    .bind(file)
    .bind(&files)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO gms_additional_parts(item_id,edition_id,primary_file_id,file_id,position,name)
         SELECT $1,$2,$3,file_id,ord,name
         FROM unnest($4::uuid[],$5::text[]) WITH ORDINALITY AS p(file_id,name,ord)",
    )
    .bind(item)
    .bind(edition)
    .bind(file)
    .bind(files)
    .bind(names)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
