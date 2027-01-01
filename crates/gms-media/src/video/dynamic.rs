// SPDX-License-Identifier: AGPL-3.0-or-later

//! Validate each independent picture before copying its original metadata.

use super::{Color, Sample, hdr10plus, hevc};
use crate::mkv::hevc::{mux, units};
use std::io;

pub mod vision;

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "expected a UHD HDR10+ IDR")
}

/// Package a short HEVC group at 25 fps into a video-only Matroska segment.
/// Every frame must carry one complete registered user-data message.
/// Reject the group as a whole if any picture or message is missing.
pub fn remux_hdr10plus(samples: &[Sample<'_>]) -> io::Result<Vec<u8>> {
    if !(1..=8).contains(&samples.len()) {
        return Err(unsupported());
    }
    for (index, sample) in samples.iter().enumerate() {
        if sample.pts != index as i64 * 400_000 {
            return Err(unsupported());
        }
        let data = units(sample.checked_bytes()?)?;
        let [vps, sps, pps, sei, idr] = data.as_slice() else {
            return Err(unsupported());
        };
        hdr10plus::parse(sei)?;
        verify_picture([vps, sps, pps, idr], sample.pts)?;
    }
    mux(samples)
}

fn verify_picture(nals: [&[u8]; 4], pts: i64) -> io::Result<()> {
    // The Main 10 decoder accepts only parameter sets and the actual slice.
    // Keep the original escaped access unit intact for the remux writer.
    let mut annex_b = Vec::new();
    for nal in nals {
        annex_b.extend([0, 0, 0, 1]);
        annex_b.extend_from_slice(nal);
    }
    let input = Sample {
        annex_b: &annex_b,
        expected_bytes: annex_b.len(),
        pts,
    };
    let picture = hevc::decode(&[input], 1)?.pop().ok_or_else(unsupported)?;
    if (picture.width, picture.height, picture.color) != (3840, 2160, Color::Hdr10) {
        return Err(unsupported());
    }
    Ok(())
}
