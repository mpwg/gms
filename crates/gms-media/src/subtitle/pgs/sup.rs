// SPDX-License-Identifier: AGPL-3.0-or-later

//! Parse self-contained SUP display sets. No palette or object is inherited.

use super::{Color, Event, Picture, Track};
use std::io;

const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_EVENTS: usize = 16_384;
const PCS: u8 = 0x16;
const WDS: u8 = 0x17;
const PDS: u8 = 0x14;
const ODS: u8 = 0x15;
const END: u8 = 0x80;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid PGS display set")
}

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "unsupported PGS display set")
}

fn word(high: u8, low: u8) -> usize {
    usize::from(u16::from_be_bytes([high, low]))
}

fn segment<'a>(input: &mut &'a [u8], expected: u8) -> io::Result<(i64, &'a [u8])> {
    let (header, bytes) = input.split_first_chunk::<13>().ok_or_else(invalid)?;
    if &header[..2] != b"PG" || header[10] != expected {
        return Err(invalid());
    }
    let pts = u32::from_be_bytes([header[2], header[3], header[4], header[5]]);
    let (body, rest) = bytes
        .split_at_checked(word(header[11], header[12]))
        .ok_or_else(invalid)?;
    *input = rest;
    // First 100 ns tick at or after this 90 kHz timestamp, rounded up.
    Ok(((i64::from(pts) * 1000 + 8) / 9, body))
}

/// Read a bounded SUP track with a final clear. See contracts/media/pgs.md.
pub fn parse(mut data: &[u8]) -> io::Result<Track> {
    if data.len() > MAX_BYTES {
        return Err(unsupported());
    }
    let mut budget = MAX_BYTES;
    let mut events = Vec::<Event>::new();
    let mut canvas = None;
    while !data.is_empty() {
        if events.len() == MAX_EVENTS {
            return Err(unsupported());
        }
        let (start, body) = segment(&mut data, PCS)?;
        if events.last().is_some_and(|event| start <= event.start) {
            return Err(invalid());
        }
        let (pcs, objects) = body.split_first_chunk::<11>().ok_or_else(invalid)?;
        let width = word(pcs[0], pcs[1]);
        let height = word(pcs[2], pcs[3]);
        if !(2..=3840).contains(&width)
            || !(2..=2160).contains(&height)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
            || *canvas.get_or_insert((width, height)) != (width, height)
            || !matches!(pcs[7], 0 | 0x40 | 0x80)
            || pcs[8] != 0
            || pcs[10] > 1
        {
            return Err(unsupported());
        }
        let window = window(&mut data, width, height)?;
        let picture = match (pcs[10], objects) {
            (0, []) => None,
            (1, _) => Some(picture(
                &mut data,
                objects,
                window.ok_or_else(invalid)?,
                pcs[9],
                &mut budget,
            )?),
            _ => return Err(invalid()),
        };
        if !segment(&mut data, END)?.1.is_empty() {
            return Err(invalid());
        }
        events.push(Event { start, picture });
    }
    let (width, height) = canvas.ok_or_else(invalid)?;
    if events.last().is_some_and(|event| event.picture.is_some())
        || events.iter().all(|event| event.picture.is_none())
    {
        return Err(invalid());
    }
    Ok(Track {
        width,
        height,
        events,
    })
}

struct Window {
    id: u8,
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

fn window(input: &mut &[u8], width: usize, height: usize) -> io::Result<Option<Window>> {
    if input.get(10) != Some(&WDS) {
        return Ok(Some(Window {
            id: 0,
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        }));
    }
    let (_, bytes) = segment(input, WDS)?;
    if bytes == [0] {
        return Ok(None);
    }
    if bytes.first().is_some_and(|&n| n > 1) {
        return Err(unsupported());
    }
    let &[1, id, xh, xl, yh, yl, wh, wl, hh, hl] = bytes else {
        return Err(invalid());
    };
    let left = word(xh, xl);
    let top = word(yh, yl);
    let right = left + word(wh, wl);
    let bottom = top + word(hh, hl);
    if right <= left || bottom <= top || right > width || bottom > height {
        return Err(invalid());
    }
    Ok(Some(Window {
        id,
        left,
        top,
        right,
        bottom,
    }))
}

fn picture(
    input: &mut &[u8],
    object: &[u8],
    window: Window,
    palette_id: u8,
    budget: &mut usize,
) -> io::Result<Picture> {
    let (entry, rest) = object.split_first_chunk::<8>().ok_or_else(invalid)?;
    if entry[3] & 0x80 != 0 {
        return Err(unsupported());
    }
    if !rest.is_empty() || entry[2] != window.id || entry[3] & !0x40 != 0 {
        return Err(invalid());
    }
    let x = word(entry[4], entry[5]);
    let y = word(entry[6], entry[7]);
    let (_, pds) = segment(input, PDS)?;
    let (_, ods) = segment(input, ODS)?;
    let (head, rle) = ods.split_first_chunk::<11>().ok_or_else(invalid)?;
    if head[3] != 0xc0 {
        return Err(unsupported());
    }
    let length = usize::from(head[4]) * 65_536 + word(head[5], head[6]);
    let width = word(head[7], head[8]);
    let height = word(head[9], head[10]);
    if head[..2] != entry[..2]
        || length != 4 + rle.len()
        || width == 0
        || height == 0
        || x < window.left
        || y < window.top
        || x + width > window.right
        || y + height > window.bottom
    {
        return Err(invalid());
    }
    // Both dimensions now fit a validated canvas. Check the cumulative
    // expansion limit before allocating any indexed bitmap.
    *budget = budget.checked_sub(width * height).ok_or_else(unsupported)?;
    let (&[id, _version], entries) = pds.split_first_chunk::<2>().ok_or_else(invalid)?;
    let (entries, tail) = entries.as_chunks::<5>();
    if id != palette_id || !tail.is_empty() || entries.len() > 256 {
        return Err(invalid());
    }
    let mut palette = Box::new([Color::default(); 256]);
    let mut defined = [false; 256];
    for &[index, y, cr, cb, alpha] in entries {
        let i = usize::from(index);
        if defined[i] {
            return Err(invalid());
        }
        if alpha != 0
            && (!(16..=235).contains(&y) || !(16..=240).contains(&cb) || !(16..=240).contains(&cr))
        {
            return Err(unsupported());
        }
        defined[i] = true;
        palette[i] = Color { y, cr, cb, alpha };
    }
    let indices = decode(rle, width, height, &defined)?;
    Ok(Picture {
        forced: entry[3] == 0x40,
        x,
        y,
        width,
        height,
        palette,
        indices,
    })
}

fn byte(data: &mut &[u8]) -> io::Result<u8> {
    data.split_off_first().copied().ok_or_else(invalid)
}

fn decode(
    mut data: &[u8],
    width: usize,
    height: usize,
    defined: &[bool; 256],
) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(width * height);
    for row in 1..=height {
        let end = row * width;
        loop {
            let first = byte(&mut data)?;
            let (index, count) = if first != 0 {
                (first, 1)
            } else {
                let control = byte(&mut data)?;
                if control == 0 {
                    break;
                }
                let length = control & 0x3f;
                let count = if control & 0x40 == 0 {
                    usize::from(length)
                } else {
                    word(length, byte(&mut data)?)
                };
                let index = if control & 0x80 == 0 {
                    0
                } else {
                    byte(&mut data)?
                };
                (index, count)
            };
            if count == 0 || count > end - out.len() || !defined[usize::from(index)] {
                return Err(invalid());
            }
            out.resize(out.len() + count, index);
        }
        if out.len() != end {
            return Err(invalid());
        }
    }
    if !data.is_empty() {
        return Err(invalid());
    }
    Ok(out)
}
