// SPDX-License-Identifier: AGPL-3.0-or-later

//! The intermediate Frame8 and Frame10 rasters are square-pixel, planar
//! 4:2:0 with chroma centered in each 2×2 cell. Check source siting first.

use std::io;

pub mod av1;
pub mod avc;
pub mod dynamic;
pub mod hdr;
pub mod hdr10plus;
pub mod hevc;
pub mod scale;

/// One picture's start-code delimited NAL units in decoding order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Sample<'a> {
    pub annex_b: &'a [u8],
    /// Expected byte count after framing, derived independently of the read.
    pub expected_bytes: usize,
    /// Presentation timestamp in 100 ns ticks.
    pub pts: i64,
}

impl<'a> Sample<'a> {
    /// Validate before handoff. A decoder may conceal a missing slice.
    pub(super) fn checked_bytes(&self) -> io::Result<&'a [u8]> {
        use std::cmp::Ordering;
        match self.annex_b.len().cmp(&self.expected_bytes) {
            Ordering::Less => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete video sample",
            )),
            Ordering::Greater => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "oversize video sample",
            )),
            Ordering::Equal => Ok(self.annex_b),
        }
    }
}

/// Convert one bounded UHD Main 10 group to fixed-rate 1080p SDR.
pub fn hevc_to_avc(
    samples: &[hevc::Sample<'_>],
    expected: usize,
    target: avc::Target,
) -> io::Result<avc::Encoded> {
    let frames = hevc::decode(samples, expected)?
        .into_iter()
        .map(|frame| {
            let half = scale::half_size(&frame, target.width, target.height)?;
            hdr::to_sdr(&half)
        })
        .collect::<io::Result<Vec<_>>>()?;
    avc::encode(&frames, target)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Color {
    /// Narrow-range BT.2020 non-constant luminance with PQ transfer.
    Hdr10,
    /// Narrow-range BT.709 SDR with 10-bit components.
    Bt709Limited,
    UnknownTransfer,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame10 {
    pub width: usize,
    pub height: usize,
    /// Presentation timestamp in 100 ns ticks.
    pub pts: i64,
    pub color: Color,
    pub y: Vec<u16>,
    pub cb: Vec<u16>,
    pub cr: Vec<u16>,
}

impl Frame10 {
    pub fn validate(&self) -> io::Result<()> {
        if !(2..=3840).contains(&self.width)
            || !(2..=2160).contains(&self.height)
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid 4:2:0 dimensions",
            ));
        }
        let pixels = self.width * self.height;
        if self.y.len() != pixels
            || self.cb.len() != pixels / 4
            || self.cr.len() != pixels / 4
            || self
                .y
                .iter()
                .chain(&self.cb)
                .chain(&self.cr)
                .any(|&v| v > 1023)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid 10-bit plane",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_plane_lengths_geometry_and_high_bits() {
        let frame = Frame10 {
            width: 2,
            height: 2,
            pts: 5,
            color: Color::UnknownTransfer,
            y: vec![0, 64, 940, 1023],
            cb: vec![512],
            cr: vec![960],
        };
        frame.validate().unwrap();
        for bad in [
            Frame10 {
                width: 0,
                ..frame.clone()
            },
            Frame10 {
                height: usize::MAX,
                ..frame.clone()
            },
            Frame10 {
                width: 1,
                height: 4,
                ..frame.clone()
            },
            Frame10 {
                height: 1,
                width: 4,
                ..frame.clone()
            },
            Frame10 {
                y: vec![0; 5],
                ..frame.clone()
            },
            Frame10 {
                cb: vec![],
                ..frame.clone()
            },
            Frame10 {
                cr: vec![0, 0],
                ..frame.clone()
            },
            Frame10 {
                y: vec![0, 0, 0, 1024],
                ..frame.clone()
            },
            Frame10 {
                cb: vec![2048],
                ..frame.clone()
            },
            Frame10 {
                cr: vec![u16::MAX],
                ..frame
            },
        ] {
            assert_eq!(
                bad.validate().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
}
