// SPDX-License-Identifier: AGPL-3.0-or-later

//! One independent AV1 Main picture. See contracts/media/av1.md.

use filmcraft_av1::Decoder;
use std::io;

mod framing;
use framing::preflight;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChromaPosition {
    Unknown,
    Vertical,
    Colocated,
}

/// Planar limited-range BT.709, 8-bit 4:2:0, no row padding.
#[derive(Debug)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub pts: i64,
    pub chroma_position: ChromaPosition,
    pub y: Vec<u8>,
    pub cb: Vec<u8>,
    pub cr: Vec<u8>,
}

struct Layout {
    width: usize,
    height: usize,
    chroma_position: ChromaPosition,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid AV1 temporal unit")
}

/// Decode one complete low-overhead AV1 Main keyframe in isolation.
/// The caller supplies the presentation time in 100 ns ticks.
pub fn decode(data: &[u8], pts: i64) -> io::Result<Picture> {
    let layout = preflight(data)?;
    let mut decoder = Decoder::new();
    let mut pictures = decoder.decode_pts(data, pts).map_err(|_| invalid())?;
    pictures.extend(decoder.flush_result().map_err(|_| invalid())?);
    if pictures.len() != 1 {
        return Err(invalid());
    }
    finish(pictures.pop().ok_or_else(invalid)?, layout, pts)
}

fn finish(raw: filmcraft_av1::Picture, layout: Layout, pts: i64) -> io::Result<Picture> {
    let Layout {
        width,
        height,
        chroma_position,
    } = layout;
    let pixels = width * height;
    if raw.draft
        || raw.pts != pts
        || raw.width as usize != width
        || raw.height as usize != height
        || raw.bit_depth != 8
        || raw.mono_chrome
        || (raw.subsampling_x, raw.subsampling_y) != (1, 1)
        || raw.full_range
        || (
            raw.color_primaries,
            raw.transfer_characteristics,
            raw.matrix_coefficients,
        ) != (1, 1, 1)
        || raw.planes.each_ref().map(Vec::len) != [pixels, pixels / 4, pixels / 4]
    {
        return Err(invalid());
    }
    let [y, cb, cr] = raw.planes;
    Ok(Picture {
        width,
        height,
        pts,
        chroma_position,
        y: plane(y)?,
        cb: plane(cb)?,
        cr: plane(cr)?,
    })
}

fn plane(samples: Vec<u16>) -> io::Result<Vec<u8>> {
    samples
        .into_iter()
        .map(|sample| u8::try_from(sample).map_err(|_| invalid()))
        .collect()
}

#[cfg(test)]
mod tests;
