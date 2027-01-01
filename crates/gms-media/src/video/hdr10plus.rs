// SPDX-License-Identifier: AGPL-3.0-or-later

//! Statistics-only Application 4, version 1. See contracts/media/hdr10plus.md.

use std::io;

const INDICES: [u32; 9] = [1, 5, 10, 25, 50, 75, 90, 95, 99];
const MAX_VALUE: u32 = 100_000;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid HDR10+ prefix SEI")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    /// Raw channel maxima in RGB order. All zeros means unavailable.
    pub maxscl: [u32; 3],
    /// Mean of per-pixel maxima, in units of 0.00001.
    pub average_maxrgb: u32,
    /// Raw values at indices 1, 5, 10, 25, 50, 75, 90, 95 and 99.
    pub distribution_values: [u32; 9],
}

/// Read one escaped HEVC prefix SEI NAL including the two-byte header,
/// without a start code or length prefix. Require a single Profile A message.
pub fn parse(nal: &[u8]) -> io::Result<Metadata> {
    let escaped = nal.strip_prefix(&[0x4e, 1]).ok_or_else(invalid)?;
    let raw = rbsp(escaped)?;
    // SEI type, payload length, T.35 registration, application and version.
    if raw[..9] != [4, 49, 0xb5, 0, 0x3c, 0, 1, 4, 1] || raw[51] != 0x80 {
        return Err(invalid());
    }

    let mut bits = raw[9..51]
        .iter()
        .flat_map(|&byte| (0..8).rev().map(move |bit| u32::from((byte >> bit) & 1)));
    let mut read = |width: usize| -> io::Result<u32> {
        (0..width).try_fold(0, |value, _| {
            Ok((value << 1) | bits.next().ok_or_else(invalid)?)
        })
    };
    // Single window, no target display or target peak luminance grid.
    if read(2)? != 1 || read(27)? != 0 || read(1)? != 0 {
        return Err(invalid());
    }
    let maxscl = [read(17)?, read(17)?, read(17)?];
    let average_maxrgb = read(17)?;
    let peak = maxscl.into_iter().max().unwrap_or_default();
    let bound = if peak == 0 { MAX_VALUE } else { peak };
    if peak > MAX_VALUE || average_maxrgb > bound || read(4)? != 9 {
        return Err(invalid());
    }
    let mut distribution_values = [0; 9];
    let mut last = 0;
    for (slot, index) in distribution_values.iter_mut().zip(INDICES) {
        if read(7)? != index {
            return Err(invalid());
        }
        *slot = read(17)?;
        // SMPTE ST 2094-40:2020 §8.5.4 fixes two entries in version 1.
        match index {
            5 if *slot == 0 => (),
            10 if *slot == 255 => (),
            5 | 10 => return Err(invalid()),
            _ if (last..=bound).contains(slot) => last = *slot,
            _ => return Err(invalid()),
        }
    }
    // Bright fraction, mastering grid, tone mapping, saturation and padding.
    if read(10)? != 0 || read(3)? != 0 || read(5)? != 0 {
        return Err(invalid());
    }
    Ok(Metadata {
        maxscl,
        average_maxrgb,
        distribution_values,
    })
}

// Bound both work and storage by the single supported RBSP size.
fn rbsp(escaped: &[u8]) -> io::Result<[u8; 52]> {
    let mut raw = [0; 52];
    let mut bytes = escaped.iter().copied();
    let mut zeros = 0;
    for slot in &mut raw {
        let mut byte = bytes.next().ok_or_else(invalid)?;
        if zeros == 2 {
            if byte < 3 {
                return Err(invalid());
            }
            if byte == 3 {
                byte = bytes.next().filter(|&b| b <= 3).ok_or_else(invalid)?;
                zeros = 0;
            }
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        *slot = byte;
    }
    if bytes.next().is_some() {
        return Err(invalid());
    }
    Ok(raw)
}

#[cfg(test)]
mod tests;
