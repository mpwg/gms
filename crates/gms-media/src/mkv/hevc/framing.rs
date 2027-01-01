// SPDX-License-Identifier: AGPL-3.0-or-later

//! HEVCDecoderConfigurationRecord and coded-picture framing for one layer.

use super::{invalid, units};
use std::io;

pub(super) struct Picture<'a> {
    pub parameters: [&'a [u8]; 3],
    pub sei: Option<&'a [u8]>,
    pub idr: &'a [u8],
}

pub(super) fn picture(data: &[u8]) -> io::Result<Picture<'_>> {
    let nals = units(data)?;
    // H.265 Table 7-1. Require base layer, temporal id zero, and one
    // complete IDR slice, optionally preceded by a prefix SEI.
    if nals.iter().any(|nal| nal[0] & 1 != 0 || nal[1] != 1) {
        return Err(invalid("unexpected HEVC layer"));
    }
    let ([vps, sps, pps], body) = nals
        .split_first_chunk::<3>()
        .ok_or_else(|| invalid("missing HEVC parameter sets"))?;
    if (vps[0], sps[0], pps[0]) != (64, 66, 68) {
        return Err(invalid("expected HEVC VPS, SPS and PPS"));
    }
    let (sei, idr) = match body {
        [idr] => (None, *idr),
        [sei, idr] if sei[0] == 78 => (Some(*sei), *idr),
        _ => return Err(invalid("unexpected HEVC picture layout")),
    };
    if !matches!(idr[0] >> 1, 19 | 20) || idr[2] & 0x80 == 0 {
        return Err(invalid("expected first HEVC IDR slice"));
    }
    Ok(Picture {
        parameters: [vps, sps, pps],
        sei,
        idr,
    })
}

pub(crate) fn configuration(parameters: [&[u8]; 3]) -> io::Result<Vec<u8>> {
    if parameters.iter().any(|n| n.len() > usize::from(u16::MAX)) {
        return Err(invalid("oversized HEVC parameter set"));
    }
    // Read the profile_tier_level fields from the unescaped VPS/SPS.
    // Preserve the actual encoded NALs, including all escape bytes, below.
    let vps =
        rust_h265::nal::parse_nal(parameters[0]).ok_or_else(|| invalid("invalid HEVC VPS"))?;
    let sps =
        rust_h265::nal::parse_nal(parameters[1]).ok_or_else(|| invalid("invalid HEVC SPS"))?;
    let profile = sps
        .rbsp
        .get(1..13)
        .ok_or_else(|| invalid("short HEVC SPS"))?;
    if vps.rbsp.get(4..16) != Some(profile)
        || vps.rbsp[0] >> 4 != sps.rbsp[0] >> 4
        || vps.rbsp[0] & 3 != 0
        || vps.rbsp[1] != 1
        || sps.rbsp[0] & 15 != 1
        || profile[0] & 0xdf != 2
        || profile[5] & 0xc0 != 0x80
    {
        return Err(invalid(
            "expected matching progressive Main 10 parameter sets",
        ));
    }
    let mut record = vec![1];
    record.extend_from_slice(profile);
    record.extend([
        0xf0, 0, 0xfc, // no spatial segmentation or parallelism indication
        0xfd, 0xfa, 0xfa, // 4:2:0 and two additional bits per component
        0x19, 0, // 25 frames per second in units of 1/256 fps
        0x4f, 3, // fixed rate, one nested layer, four-byte lengths, three arrays
    ]);
    for nal in parameters {
        record.extend([0x80 | (nal[0] >> 1), 0, 1]); // complete array, one NAL
        record.extend((nal.len() as u16).to_be_bytes());
        record.extend_from_slice(nal);
    }
    Ok(record)
}
