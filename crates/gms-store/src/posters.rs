// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local primary images for catalog items. Recognize bounded raster headers
//! and framing at import time. No pixel decoding or checksum verification.

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::artwork::{self, Kind};

#[derive(Debug, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Format {
    Png,
    Jpeg,
}

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("unsupported, malformed or oversized poster")]
    Invalid,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(sqlx::FromRow)]
pub struct Poster {
    pub format: Format,
    pub length: i32,
    pub data: Option<Vec<u8>>,
}

pub const MAX_BYTES: usize = 8 * 1024 * 1024;

pub fn validate(bytes: &[u8]) -> Result<Format, SaveError> {
    Ok(inspect(bytes)?.format)
}

/// Return the encoded width and height in pixels after checking the image framing.
pub fn dimensions(bytes: &[u8]) -> Result<(u32, u32), SaveError> {
    let header = inspect(bytes)?;
    Ok((u32::from(header.width), u32::from(header.height)))
}

pub(crate) struct Header {
    pub(crate) format: Format,
    pub(crate) width: u16,
    pub(crate) height: u16,
}

pub(crate) fn inspect(bytes: &[u8]) -> Result<Header, SaveError> {
    if bytes.len() > MAX_BYTES {
        return Err(SaveError::Invalid);
    }
    png(bytes).or_else(|| jpeg(bytes)).ok_or(SaveError::Invalid)
}

/// Replace the local poster from an authorized catalog import. A failed
/// validation leaves the previous image untouched.
pub async fn save(db: &mut PgConnection, item_id: Uuid, bytes: &[u8]) -> Result<(), SaveError> {
    artwork::store(db, item_id, Kind::Primary, None, bytes).await
}

/// Resolve visibility and image in a single snapshot. HEAD only needs the
/// format and length, so leave large binary values in PostgreSQL.
pub async fn get(
    pool: &PgPool,
    actor: Uuid,
    item_id: Uuid,
    include_data: bool,
) -> sqlx::Result<Option<Poster>> {
    Ok(
        artwork::get(pool, actor, item_id, Kind::Primary, include_data)
            .await?
            .map(|image| Poster {
                format: image.format,
                length: image.length,
                data: image.data,
            }),
    )
}

// PNG (3rd edition) §§5, 11.2. Require a bounded IHDR, image data and IEND.
fn png(bytes: &[u8]) -> Option<Header> {
    let (header, mut chunks) = bytes
        .strip_prefix(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")?
        .split_at_checked(17)?;
    let width = u16::try_from(u32::from_be_bytes(header[..4].try_into().ok()?)).ok()?;
    let height = u16::try_from(u32::from_be_bytes(header[4..8].try_into().ok()?)).ok()?;
    let valid_depth = match header[9] {
        0 => matches!(header[8], 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(header[8], 8 | 16),
        3 => matches!(header[8], 1 | 2 | 4 | 8),
        _ => false,
    };
    if !(1..=8192).contains(&width)
        || !(1..=8192).contains(&height)
        || !valid_depth
        || !matches!(header[10..13], [0, 0, 0 | 1])
    {
        return None;
    }
    let mut has_data = false;
    for _ in 0..4096 {
        let (prefix, rest) = chunks.split_at_checked(8)?;
        let size = u32::from_be_bytes(prefix[..4].try_into().ok()?) as usize;
        chunks = rest.get(size..)?.get(4..)?; // Skip payload and CRC.
        match &prefix[4..] {
            b"IDAT" => has_data |= size != 0,
            b"IEND" => {
                return (has_data && size == 0 && chunks.is_empty()).then_some(Header {
                    format: Format::Png,
                    width,
                    height,
                });
            }
            b"IHDR" | b"acTL" => return None,
            _ => {}
        }
    }
    None
}

// ITU-T T.81, Annex B. Follow marker lengths to the first scan. Accept
// eight-bit sequential and progressive Huffman frames with known dimensions.
fn jpeg(bytes: &[u8]) -> Option<Header> {
    let mut segments = bytes
        .strip_prefix(&[0xff, 0xd8])?
        .strip_suffix(&[0xff, 0xd9])?;
    let mut frame = None;
    for _ in 0..4096 {
        let mut marker = segments.strip_prefix(&[0xff])?;
        while let Some(rest) = marker.strip_prefix(&[0xff]) {
            marker = rest;
        }
        let (&kind, rest) = marker.split_first()?;
        let size = usize::from(u16::from_be_bytes(*rest.first_chunk()?));
        let (segment, next) = rest.split_at_checked(size)?;
        let data = segment.get(2..)?;
        match kind {
            0xc0..=0xc2 if frame.is_none() => {
                let [8, h, h2, w, w2, count, components @ ..] = data else {
                    return None;
                };
                let width = u16::from_be_bytes([*w, *w2]);
                let height = u16::from_be_bytes([*h, *h2]);
                if !(1..=8192).contains(&width)
                    || !(1..=8192).contains(&height)
                    || !(1..=4).contains(count)
                    || components.len() != 3 * usize::from(*count)
                {
                    return None;
                }
                frame = Some(Header {
                    format: Format::Jpeg,
                    width,
                    height,
                });
            }
            0xda => {
                let frame = frame?;
                let count = usize::from(*data.first()?);
                return ((1..=4).contains(&count) && size == 6 + 2 * count && !next.is_empty())
                    .then_some(frame);
            }
            0xc4 | 0xdb | 0xdd | 0xe0..=0xef | 0xfe => {}
            _ => return None,
        }
        segments = next;
    }
    None
}
