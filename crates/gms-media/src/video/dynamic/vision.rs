// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bounded profile 8.1 fallback. See contracts/media/dv81.md.

use crate::{
    mkv::hevc::{mux, units},
    video::Sample,
};
use dolby_vision::rpu::{dovi_rpu::DoviRpu, extension_metadata::blocks::ExtMetadataBlock};
use std::io;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    Hdr10,
    Sdr,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    UnverifiedBase,
    NoSdrConversion,
    InvalidMetadata,
    InvalidPicture,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Refusal {
    pub profile: u8,
    pub compatibility_id: u8,
    pub reason: Reason,
}

/// Return HDR10 Matroska bytes only after independently checking the base.
/// A compatible profile number by itself cannot authorize conversion.
pub fn select(config: &[u8; 24], sample: Sample<'_>, target: Target) -> Result<Vec<u8>, Refusal> {
    choose(config, sample, target, None)
}

fn choose(
    config: &[u8; 24],
    sample: Sample<'_>,
    target: Target,
    light: Option<(u16, u16)>,
) -> Result<Vec<u8>, Refusal> {
    let refusal = |reason| Refusal {
        profile: config[2] >> 1,
        compatibility_id: config[4] >> 4,
        reason,
    };
    // Version 1.0, profile 8 level 7, RPU + BL, no EL, compatibility 1.
    if config[..5] != [1, 0, 0x10, 0x3d, 0x10] || config[5..].iter().any(|&b| b != 0) {
        return Err(refusal(Reason::UnverifiedBase));
    }
    if target == Target::Sdr {
        return Err(refusal(Reason::NoSdrConversion));
    }
    let picture = |_: io::Error| refusal(Reason::InvalidPicture);
    if sample.pts != 0 {
        return Err(refusal(Reason::InvalidPicture));
    }
    let nals = units(sample.checked_bytes().map_err(picture)?).map_err(picture)?;
    let [vps, sps, pps, sei, idr, rpu] = nals.as_slice() else {
        return Err(refusal(Reason::InvalidMetadata));
    };
    if !valid_metadata(sei, rpu, light) {
        return Err(refusal(Reason::InvalidMetadata));
    }
    super::verify_picture([vps, sps, pps, idr], sample.pts).map_err(picture)?;

    // Drop only the RPU. Keep the two static messages and their escaped bytes.
    let mut annex_b = Vec::with_capacity(sample.expected_bytes);
    for unit in &nals[..5] {
        annex_b.extend([0, 0, 0, 1]);
        annex_b.extend_from_slice(unit);
    }
    mux(&[Sample {
        annex_b: &annex_b,
        expected_bytes: annex_b.len(),
        pts: sample.pts,
    }])
    .map_err(picture)
}

fn valid_metadata(sei: &[u8], rpu: &[u8], container: Option<(u16, u16)>) -> bool {
    if !sei.starts_with(&[0x4e, 1])
        || sei.len() > 64
        || !rpu.starts_with(&[0x7c, 1, 0x19])
        || !(16..=2048).contains(&rpu.len())
    {
        return false;
    }
    let Some(unit) = rust_h265::nal::parse_nal(sei) else {
        return false;
    };
    let fields = unit.rbsp.as_ref();
    // H.265 D.2.28 and D.2.35. BT.2020 primaries in G-B-R order,
    // a D65 white point and 1000 / 0.0001 cd/m² mastering limits.
    if fields.len() != 33
        || fields[..2] != [137, 24]
        || fields[26..28] != [144, 4]
        || fields[32] != 0x80
        || h264r_common::bits::insert_emulation_prevention(fields) != sei[2..]
        || fields[2..18]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_be_bytes)
            .ne([8500, 39850, 6550, 2300, 35400, 14600, 15635, 16450])
        || fields[18..22] != 10_000_000u32.to_be_bytes()
        || fields[22..26] != 1u32.to_be_bytes()
    {
        return false;
    }
    let cll = u16::from_be_bytes([fields[28], fields[29]]);
    let fall = u16::from_be_bytes([fields[30], fields[31]]);
    if fall == 0
        || fall > cll
        || cll > 1000
        || container.is_some_and(|values| values != (cll, fall))
    {
        return false;
    }

    let Ok(data) = DoviRpu::parse_unspec62_nalu(rpu) else {
        return false;
    };
    let header = &data.header;
    let Some(dm) = &data.vdr_dm_data else {
        return false;
    };
    let Some(ExtMetadataBlock::Level6(light)) = dm.get_block(6) else {
        return false;
    };
    let Some(ExtMetadataBlock::Level5(area)) = dm.get_block(5) else {
        return false;
    };
    data.dovi_profile == 8
        && header.validate(8).is_ok()
        && !header.use_prev_vdr_rpu_flag
        && header.disable_residual_flag
        && !header.bl_video_full_range_flag
        && header.bl_bit_depth_minus8 == 2
        && dm.validate().is_ok()
        && dm.scene_refresh_flag == 1
        && area.get_offsets() == (0, 0, 0, 0)
        && light.validate().is_ok()
        && light.max_display_mastering_luminance == 1000
        && light.min_display_mastering_luminance == 1
        && light.max_content_light_level == cll
        && light.max_frame_average_light_level == fall
        && data
            .write_hevc_unspec62_nalu()
            .is_ok_and(|bytes| bytes == rpu)
}

/// Validate the Matroska mapping, bitstream and static light metadata.
/// A refusal preserves the signalled profile and compatibility ID.
pub fn from_matroska(
    source: &mut (impl io::Read + io::Seek),
    target: Target,
) -> io::Result<Vec<u8>> {
    let input = crate::mkv::vision::read(source)?;
    let sample = Sample {
        annex_b: &input.annex_b,
        expected_bytes: input.annex_b.len(),
        pts: 0,
    };
    choose(
        &input.config,
        sample,
        target,
        Some((input.max_cll, input.max_fall)),
    )
    .map_err(|refusal| {
        let (kind, message) = match refusal.reason {
            Reason::UnverifiedBase => (io::ErrorKind::Unsupported, "unverified HDR10 base layer"),
            Reason::NoSdrConversion => (io::ErrorKind::Unsupported, "SDR conversion unavailable"),
            Reason::InvalidMetadata => (
                io::ErrorKind::InvalidData,
                "invalid static or dynamic metadata",
            ),
            Reason::InvalidPicture => (io::ErrorKind::InvalidData, "invalid base layer picture"),
        };
        io::Error::new(
            kind,
            format!(
                "Dolby Vision {}.{}: {message}",
                refusal.profile, refusal.compatibility_id
            ),
        )
    })
}
