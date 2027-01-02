// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only Matroska font attachments (RFC 9559 §§5.1.6 and 21).

use super::{ATTACHMENTS, CLUSTER, Element, Reader, SEGMENT, invalid, segment, set_once};
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

#[derive(Debug, PartialEq, Eq)]
pub struct Font {
    /// Zero-based position among all AttachedFile elements, including non-fonts.
    pub ordinal: usize,
    pub file_name: String,
    pub mime_type: String,
}

/// Identify TrueType and OpenType attachments by name, MIME type and signature.
/// Inspect up to 128 attachments, 16 MiB of headers and 262,144 elements.
/// Skip unsupported or incomplete entries without parsing any font tables.
pub fn list<R: Read + Seek>(reader: &mut R) -> io::Result<Vec<Font>> {
    Ok(entries(reader)?.into_iter().map(|(font, _)| font).collect())
}

/// Recheck the attachment list and read the selected original bytes (at most
/// 16 MiB). Missing and unsupported attachments return `None`.
pub fn extract<R: Read + Seek>(
    reader: &mut R,
    ordinal: usize,
) -> io::Result<Option<(Font, Vec<u8>)>> {
    let Some((font, data)) = entries(reader)?
        .into_iter()
        .find(|(font, _)| font.ordinal == ordinal)
    else {
        return Ok(None);
    };
    reader.seek(SeekFrom::Start(data.start))?;
    let mut bytes = vec![0; (data.end - data.start) as usize];
    reader.read_exact(&mut bytes)?;
    Ok(Some((font, bytes)))
}

fn entries<R: Read + Seek>(reader: &mut R) -> io::Result<Vec<(Font, Range<u64>)>> {
    let mut file = 0..reader.seek(SeekFrom::End(0))?;
    reader.rewind()?;
    let mut input = Reader::new(reader, 16 * 1024 * 1024);
    let mut segment = segment(&mut input, &mut file)?;
    if !file.is_empty() {
        return Err(invalid("expected one Matroska segment"));
    }
    let mut attachments = None;
    while let Some(item) = input.next_allow_unknown(&mut segment.data, Some(CLUSTER))? {
        match item.id {
            // Walk child headers until the next level-one element. Never
            // search compressed block data for an Attachments ID.
            CLUSTER if item.unknown_size => segment.data.start = item.data.start,
            ATTACHMENTS => set_once(&mut attachments, item.data)?,
            SEGMENT => return Err(invalid("unexpected Matroska segment")),
            _ => (),
        }
    }
    let mut fonts = Vec::new();
    let Some(mut fields) = attachments else {
        return Ok(fonts);
    };
    let mut ordinal = 0;
    while let Some(entry) = input.next(&mut fields)? {
        if entry.id != 0x61a7 {
            continue;
        }
        if ordinal >= 128 {
            return Err(invalid("too many Matroska attachments"));
        }
        if let Some(font) = attached_file(&mut input, entry.data, ordinal)? {
            fonts.push(font);
        }
        ordinal += 1;
    }
    Ok(fonts)
}

fn attached_file<R: Read + Seek>(
    input: &mut Reader<'_, R>,
    mut fields: Range<u64>,
    ordinal: usize,
) -> io::Result<Option<(Font, Range<u64>)>> {
    let mut name = None;
    let mut mime = None;
    let mut data = None;
    let mut uid = None;
    while let Some(field) = input.next(&mut fields)? {
        match field.id {
            0x466e => set_once(&mut name, label(input, &field)?)?,
            0x4660 => set_once(&mut mime, label(input, &field)?)?,
            0x46ae => set_once(&mut uid, input.uint(&field)?)?,
            0x465c => {
                let payload = if (12..=16 * 1024 * 1024).contains(&field.len()) {
                    Some((input.prefix::<4>(&field)?, field.data))
                } else {
                    None
                };
                set_once(&mut data, payload)?;
            }
            _ => (),
        }
    }
    let (Some(file_name), Some(mime_type), Some((signature, range))) =
        (name.flatten(), mime.flatten(), data.flatten())
    else {
        return Ok(None);
    };
    if uid.unwrap_or(0) == 0 || !supported(&file_name, &mime_type, &signature) {
        return Ok(None);
    }
    Ok(Some((
        Font {
            ordinal,
            file_name,
            mime_type,
        },
        range,
    )))
}

// Keep the full label for validation. A NUL must not hide a second suffix.
fn label<R: Read + Seek>(input: &mut Reader<'_, R>, field: &Element) -> io::Result<Option<String>> {
    if field.len() > 255 {
        return Ok(None);
    }
    let mut bytes = vec![0; field.len() as usize];
    input.read(&mut bytes)?;
    Ok(String::from_utf8(bytes).ok())
}

// A client may save the file on Windows, where device names remain reserved
// even with extensions and superscript digits. See Microsoft's Naming Files,
// Paths, and Namespaces (Naming Conventions).
fn reserved_device(stem: &str) -> bool {
    let base = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_lowercase();
    matches!(base.as_str(), "con" | "aux" | "nul" | "prn")
        || base
            .strip_prefix("com")
            .or_else(|| base.strip_prefix("lpt"))
            .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
}

/// Derive a canonical font type for a safe filename and matching signature.
/// A four-byte signature identifies the container only, not its font tables.
pub fn font_mime(name: &str, magic: &[u8; 4]) -> Option<&'static str> {
    let (stem, ext) = name.rsplit_once('.')?;
    if name.len() > 255
        || stem.is_empty()
        || stem.trim() != stem
        || stem.starts_with('.')
        || name.contains("..")
        || reserved_device(stem)
        || !stem
            .chars()
            .all(|c| c.is_alphanumeric() || " ._()-+[]".contains(c))
    {
        return None;
    }
    // RFC 8081 §4.4. An OpenType font can contain TrueType or CFF outlines.
    if ext.eq_ignore_ascii_case("ttf") && magic == b"\0\x01\0\0" {
        Some("font/ttf")
    } else if ext.eq_ignore_ascii_case("otf") && matches!(magic, b"OTTO" | b"\0\x01\0\0") {
        Some("font/otf")
    } else {
        None
    }
}

fn supported(name: &str, mime: &str, magic: &[u8; 4]) -> bool {
    let Some(canonical) = font_mime(name, magic) else {
        return false;
    };
    let mime = mime.to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "font/sfnt" | "application/font-sfnt" | "application/x-truetype-font"
    ) || mime == canonical
        || matches!(
            (canonical, mime.as_str()),
            ("font/ttf", "application/x-font-ttf") | ("font/otf", "application/vnd.ms-opentype")
        )
}
