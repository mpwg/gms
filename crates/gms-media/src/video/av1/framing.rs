// SPDX-License-Identifier: AGPL-3.0-or-later

//! AV1 §§5.3, 5.5 and 5.9 through tile layout, without picture allocations.

use super::{ChromaPosition, Layout, Signal, invalid};
use std::io;

pub(super) fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "unsupported AV1 keyframe profile",
    )
}

pub(super) fn preflight(data: &[u8]) -> io::Result<Layout> {
    if data.len() > 4 * 1024 * 1024 {
        return Err(unsupported());
    }
    // Implicit layer 0, explicit sizes, no extensions or reserved bits.
    let data = data.strip_prefix(&[0x12, 0]).unwrap_or(data);
    let (sequence, data) = obu(data, 0x0a)?;
    let (frame, remaining) = obu(data, 0x32)?;
    if !remaining.is_empty() {
        return Err(invalid());
    }
    let mut bits = Bits::new(sequence);
    // Main, ordinary video header, no timing or display model, one
    // operating point with operating_point_idc = 0.
    if bits.read(24)? != 0 {
        return Err(unsupported());
    }
    let level = bits.read(5)?;
    if level > 7 {
        bits.read(1)?; // tier
    }
    let width_bits = bits.read(4)? + 1;
    let height_bits = bits.read(4)? + 1;
    let width = bits.read(width_bits)? + 1;
    let height = bits.read(height_bits)? + 1;
    let frame_ids = bits.read(1)? != 0;
    if !(2..=3840).contains(&width)
        || !(2..=2160).contains(&height)
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || frame_ids
    {
        return Err(unsupported());
    }
    let block = if bits.read(1)? == 0 { 64 } else { 128 };
    bits.read(6)?; // intra filters and inter prediction tools
    let order = bits.read(1)? != 0;
    if order {
        bits.read(2)?; // joint compound and reference motion vectors
    }
    if bits.read(2)? != 0 {
        // neither select nor force screen content tools
        return Err(unsupported());
    }
    let order_bits = if order { bits.read(3)? + 1 } else { 0 };
    if bits.read(1)? != 0 {
        // super-resolution
        return Err(unsupported());
    }
    bits.read(2)?; // CDEF and restoration
    // Non-monochrome Main implies 4:2:0. Require explicit color fields.
    let depth = if bits.read(1)? == 0 { 8 } else { 10 };
    if bits.read(2)? != 0b01 {
        return Err(unsupported());
    }
    let signal = Signal::identify(
        depth,
        bits.read(8)? as u8,
        bits.read(8)? as u8,
        bits.read(8)? as u8,
    )
    .ok_or_else(unsupported)?;
    if bits.read(1)? != 0 {
        // full range
        return Err(unsupported());
    }
    let chroma_position = match bits.read(2)? {
        0 => ChromaPosition::Unknown,
        1 => ChromaPosition::Vertical,
        2 => ChromaPosition::Colocated,
        _ => return Err(invalid()),
    };
    bits.read(1)?; // separate_uv_delta_q
    if bits.read(1)? != 0 {
        // film grain
        return Err(unsupported());
    }
    if bits.read(1)? != 1 || bits.remaining() >= 8 || bits.read(bits.remaining())? != 0 {
        return Err(invalid());
    }

    let mut bits = Bits::new(frame);
    // No show-existing, KEY_FRAME, show_frame. Geometry is fixed before
    // entropy decoding, even if a packet attempts a larger frame size.
    if bits.read(4)? != 0b0001 {
        return Err(unsupported());
    }
    let disable_cdf_update = bits.read(1)? != 0;
    if bits.read(1)? != 0 {
        // frame size override
        return Err(unsupported());
    }
    bits.read(order_bits)?;
    if bits.read(1)? != 0 {
        // different render dimensions
        return Err(unsupported());
    }
    if !disable_cdf_update {
        bits.read(1)?;
    }
    // One tile fits the maximum dimensions. Refuse non-uniform spacing
    // and either increment when more than one superblock is present.
    if bits.read(1)? != 1
        || (width > block && bits.read(1)? != 0)
        || (height > block && bits.read(1)? != 0)
    {
        return Err(unsupported());
    }
    Ok(Layout {
        width,
        height,
        chroma_position,
        signal,
    })
}

fn obu(data: &[u8], header: u8) -> io::Result<(&[u8], &[u8])> {
    let mut data = data.strip_prefix(&[header]).ok_or_else(invalid)?;
    let mut size = 0;
    // A minimal LEB128 length under the input cap takes at most four bytes.
    for shift in [0, 7, 14, 21] {
        let (&part, rest) = data.split_first().ok_or_else(invalid)?;
        size |= usize::from(part & 0x7f) << shift;
        if part < 0x80 {
            if part == 0 {
                return Err(invalid()); // empty unit or redundant final group
            }
            return rest.split_at_checked(size).ok_or_else(invalid);
        }
        data = rest;
    }
    Err(invalid())
}

struct Bits<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() * 8 - self.offset
    }

    fn read(&mut self, n: usize) -> io::Result<usize> {
        if n > self.remaining() {
            return Err(invalid());
        }
        let mut value = 0;
        for i in self.offset..self.offset + n {
            value = (value << 1) | usize::from((self.bytes[i / 8] >> (7 - i % 8)) & 1);
        }
        self.offset += n;
        Ok(value)
    }
}
