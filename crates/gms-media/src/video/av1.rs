// SPDX-License-Identifier: AGPL-3.0-or-later

//! One independent AV1 Main picture. See contracts/media/av1.md and av1-hdr.md.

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

/// Planar limited-range BT.2020 PQ, 10-bit 4:2:0, no row padding.
#[derive(Debug)]
pub struct Picture10 {
    pub width: usize,
    pub height: usize,
    pub pts: i64,
    pub chroma_position: ChromaPosition,
    pub y: Vec<u16>,
    pub cb: Vec<u16>,
    pub cr: Vec<u16>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Signal {
    Bt709,
    Hdr10,
}

impl Signal {
    fn identify(depth: u8, primaries: u8, transfer: u8, matrix: u8) -> Option<Self> {
        match (depth, primaries, transfer, matrix) {
            (8, 1, 1, 1) => Some(Self::Bt709),
            (10, 9, 16, 9) => Some(Self::Hdr10),
            _ => None,
        }
    }
}

struct Layout {
    width: usize,
    height: usize,
    chroma_position: ChromaPosition,
    signal: Signal,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid AV1 temporal unit")
}

/// Decode one complete low-overhead AV1 Main 8-bit BT.709 keyframe in isolation.
/// The caller supplies the presentation time in 100 ns ticks.
pub fn decode(data: &[u8], pts: i64) -> io::Result<Picture> {
    let (layout, [y, cb, cr]) = decode_one(data, pts, Signal::Bt709)?;
    Ok(Picture {
        width: layout.width,
        height: layout.height,
        pts,
        chroma_position: layout.chroma_position,
        y: plane(y)?,
        cb: plane(cb)?,
        cr: plane(cr)?,
    })
}

/// Decode one independent AV1 Main 10-bit PQ keyframe without resampling
/// the chroma or applying a transfer function. PTS uses 100 ns ticks.
pub fn decode_hdr10(data: &[u8], pts: i64) -> io::Result<Picture10> {
    let (layout, [y, cb, cr]) = decode_one(data, pts, Signal::Hdr10)?;
    Ok(Picture10 {
        width: layout.width,
        height: layout.height,
        pts,
        chroma_position: layout.chroma_position,
        y,
        cb,
        cr,
    })
}

fn decode_one(data: &[u8], pts: i64, signal: Signal) -> io::Result<(Layout, [Vec<u16>; 3])> {
    let layout = preflight(data)?;
    if layout.signal != signal {
        return Err(framing::unsupported());
    }
    let mut decoder = Decoder::new();
    let mut pictures = decoder.decode_pts(data, pts).map_err(|_| invalid())?;
    pictures.extend(decoder.flush_result().map_err(|_| invalid())?);
    if pictures.len() != 1 {
        return Err(invalid());
    }
    finish(pictures.pop().ok_or_else(invalid)?, layout, pts)
}

fn finish(
    raw: filmcraft_av1::Picture,
    layout: Layout,
    pts: i64,
) -> io::Result<(Layout, [Vec<u16>; 3])> {
    let pixels = layout.width * layout.height;
    if raw.draft
        || raw.pts != pts
        || raw.width as usize != layout.width
        || raw.height as usize != layout.height
        || raw.mono_chrome
        || (raw.subsampling_x, raw.subsampling_y) != (1, 1)
        || raw.full_range
        || Signal::identify(
            raw.bit_depth,
            raw.color_primaries,
            raw.transfer_characteristics,
            raw.matrix_coefficients,
        ) != Some(layout.signal)
        || raw.planes.each_ref().map(Vec::len) != [pixels, pixels / 4, pixels / 4]
        || raw
            .planes
            .iter()
            .flatten()
            .any(|&v| v >= 1 << raw.bit_depth)
    {
        return Err(invalid());
    }
    Ok((layout, raw.planes))
}

fn plane(samples: Vec<u16>) -> io::Result<Vec<u8>> {
    samples
        .into_iter()
        .map(|sample| u8::try_from(sample).map_err(|_| invalid()))
        .collect()
}

#[cfg(test)]
mod tests;
