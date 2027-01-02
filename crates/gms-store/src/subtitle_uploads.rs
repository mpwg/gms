// SPDX-License-Identifier: AGPL-3.0-or-later

//! Server-owned text subtitles. Only the originally assigned item, edition
//! and scan identity can expose an upload.

use crate::{accounts::AccountError, devices, media_segments::Source, sessions::Session};
use gms_media::subtitle::{Format, Sidecar, language};
use sqlx::{PgPool, Row, postgres::PgRow};
use uuid::Uuid;

/// Indices below this bound belong to container tracks and local sidecars.
pub const FIRST_INDEX: i32 = 1 << 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub index: i32,
    pub track: Sidecar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("administrator access required")]
    Forbidden,
    #[error("invalid subtitle or ambiguous source")]
    Invalid,
    #[error("subtitle or source unavailable")]
    NotFound,
    #[error("subtitle storage unavailable")]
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
    fn from(_: sqlx::Error) -> Self {
        Self::Database
    }
}

fn metadata(row: &PgRow) -> sqlx::Result<Upload> {
    let format = match row.try_get("format")? {
        "srt" => Format::Srt,
        "ass" => Format::Ass,
        "vtt" => Format::WebVtt,
        _ => {
            return Err(sqlx::Error::Protocol(
                "unknown uploaded subtitle format".into(),
            ));
        }
    };
    Ok(Upload {
        index: row.try_get("stream_index")?,
        track: Sidecar {
            format,
            language: Some(row.try_get("language")?),
            forced: row.try_get("forced")?,
            hearing_impaired: row.try_get("hearing_impaired")?,
            default: false,
        },
    })
}

/// Playback negotiation needs only metadata. Leave the text in PostgreSQL.
pub async fn list(pool: &PgPool, actor: Uuid, item: Uuid, file: Uuid) -> sqlx::Result<Vec<Upload>> {
    sqlx::query(
        "SELECT stream_index, language, format, forced, hearing_impaired
         FROM gms_readable_libraries($1) l JOIN gms_active_subtitle_uploads u ON u.library_id=l.id
         WHERE u.item_id=$2 AND u.file_id=$3 ORDER BY stream_index",
    )
    .bind(actor)
    .bind(item)
    .bind(file)
    .try_map(|row| metadata(&row))
    .fetch_all(pool)
    .await
}

/// Recheck visibility and the exact source for each delivery.
pub async fn read(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    file: Uuid,
    index: i32,
) -> sqlx::Result<Option<(Upload, Vec<u8>)>> {
    sqlx::query(
        "SELECT stream_index, language, format, forced, hearing_impaired, payload
         FROM gms_readable_libraries($1) l JOIN gms_active_subtitle_uploads u ON u.library_id=l.id
         WHERE u.item_id=$2 AND u.file_id=$3 AND u.stream_index=$4",
    )
    .bind(actor)
    .bind(item)
    .bind(file)
    .bind(index)
    .try_map(|row: PgRow| Ok((metadata(&row)?, row.try_get("payload")?)))
    .fetch_optional(pool)
    .await
}

/// Store already parsed text, preserving the original bytes including any BOM.
/// The request identifies only the item. Its one active source must still be
/// the same edition and file the caller verified before the transaction.
pub async fn insert(
    pool: &PgPool,
    actor: &Session,
    identity: Source,
    track: &Sidecar,
    bytes: &[u8],
) -> Result<i32, Error> {
    let Source {
        item,
        edition,
        file,
    } = identity;
    let mut tx = devices::admin(pool, actor).await?;
    let code = track
        .language
        .as_deref()
        .filter(|code| language(code))
        .ok_or(Error::Invalid)?;
    let format = match track.format {
        Format::Srt => "srt",
        Format::Ass => "ass",
        Format::WebVtt => "vtt",
        Format::Pgs => return Err(Error::Invalid),
    };
    if track.default
        || bytes.len() > 8 * 1024 * 1024
        || !str::from_utf8(bytes).is_ok_and(|text| {
            !text.contains('\0')
                && !text
                    .strip_prefix('\u{feff}')
                    .unwrap_or(text)
                    .trim()
                    .is_empty()
        })
    {
        return Err(Error::Invalid);
    }

    // Lock the scanned file and its assignment through the source view.
    // Take at most two rows in a fixed order to detect competing cuts.
    let sources: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT edition_id, file_id FROM gms_segment_sources WHERE item_id=$1
         ORDER BY file_id, edition_id LIMIT 2 FOR NO KEY UPDATE",
    )
    .bind(item)
    .fetch_all(&mut *tx)
    .await?;
    if sources.len() > 1 {
        return Err(Error::Invalid);
    }
    if sources.first() != Some(&(edition, file)) {
        return Err(Error::NotFound);
    }
    // Count all retained uploads after locking. Restoring an episode's
    // assignment can make its hidden uploads visible again.
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM subtitle_uploads WHERE file_id=$1")
        .bind(file)
        .fetch_one(&mut *tx)
        .await?;
    if count >= 64 {
        return Err(Error::Invalid);
    }
    let index = sqlx::query_scalar(
        "INSERT INTO subtitle_uploads(item_id, edition_id, file_id, language, format,
                                      forced, hearing_impaired, payload)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING stream_index",
    )
    .bind(item)
    .bind(edition)
    .bind(file)
    .bind(code)
    .bind(format)
    .bind(track.forced)
    .bind(track.hearing_impaired)
    .bind(bytes)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(index)
}

/// Delete only the requested upload while its original assignment is active.
pub async fn remove(pool: &PgPool, actor: &Session, item: Uuid, index: i32) -> Result<(), Error> {
    let mut tx = devices::admin(pool, actor).await?;
    let result = sqlx::query(
        "DELETE FROM subtitle_uploads u USING gms_active_subtitle_uploads a
         WHERE a.item_id=$1 AND a.stream_index=$2 AND u.stream_index=a.stream_index",
    )
    .bind(item)
    .bind(index)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    tx.commit().await?;
    Ok(())
}
