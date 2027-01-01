// SPDX-License-Identifier: AGPL-3.0-or-later

//! One independent HEVC Main 10 picture with HDR10 static metadata and a
//! Dolby Vision 8.1 RPU. See contracts/media/dv81.md.

use super::{find, hevc_vectors, nal, one, unsigned};

const RPU: &[u8] = include_bytes!("../../../../contracts/media/dv81/gray.rpu");

pub fn access_unit() -> Vec<u8> {
    let gray = hevc_vectors::gray().annex_b;
    let slice = find(&gray, 20);
    let mut au = gray[..slice].to_vec();
    // H.265 D.2.28. BT.2020 green, blue, red and D65 in units of 1/50000.
    au.extend([0, 0, 0, 1, 39 << 1, 1, 137, 24]);
    for value in [8500u16, 39850, 6550, 2300, 35400, 14600, 15635, 16450] {
        au.extend(value.to_be_bytes());
    }
    au.extend(10_000_000u32.to_be_bytes()); // 1000 cd/m²
    au.extend([0, 0, 3, 0, 1]); // 0.0001 cd/m², with emulation prevention
    au.extend([144, 4, 0, 100, 0, 100, 0x80]); // D.2.35 and rbsp_trailing_bits
    au.extend_from_slice(&gray[slice..]);
    au.extend([0, 0, 0, 1]);
    au.extend_from_slice(RPU);
    au
}

fn element(id: u32, payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let width = (1..=4).find(|n| len < (1 << (7 * n)) - 1).unwrap();
    let size = (len | (1 << (7 * width))).to_be_bytes();
    [
        &id.to_be_bytes()[id.leading_zeros() as usize / 8..],
        &size[size.len() - width..],
        payload,
    ]
    .concat()
}

fn uint(id: u32, value: u32) -> Vec<u8> {
    let start = (value.leading_zeros() as usize / 8).min(3);
    element(id, &value.to_be_bytes()[start..])
}

fn group(id: u32, fields: &[Vec<u8>]) -> Vec<u8> {
    element(id, &fields.concat())
}

fn video() -> Vec<u8> {
    // RFC 9559 orders the chromaticities as red, green, blue and white.
    let values = [
        0.708f64, 0.292, 0.170, 0.797, 0.131, 0.046, 0.3127, 0.329, 1000.0, 0.0001,
    ];
    let mut mastering = Vec::new();
    for (id, value) in (0x55d1..).zip(values) {
        mastering.extend(element(id, &value.to_be_bytes()));
    }
    let color = group(
        0x55b0,
        &[
            uint(0x55b1, 9),
            uint(0x55b2, 10),
            uint(0x55b7, 2),
            uint(0x55b8, 2), // centered 4:2:0
            uint(0x55b9, 1),
            uint(0x55ba, 16),
            uint(0x55bb, 9),
            uint(0x55bc, 100),
            uint(0x55bd, 100),
            element(0x55d0, &mastering),
        ],
    );
    group(
        0xe0,
        &[uint(0x9a, 2), uint(0xb0, 3840), uint(0xba, 2160), color],
    )
}

fn track(config: &[u8]) -> Vec<u8> {
    let mut dv = [0u8; 24];
    // Version 1.0, profile 8, level 7, RPU + BL, HDR10 compatibility.
    dv[..5].copy_from_slice(&[1, 0, 8 << 1, (7 << 3) | 5, 1 << 4]);
    let mapping = group(0x41e4, &[element(0x41e7, b"dvvC"), element(0x41ed, &dv)]);
    group(
        0xae,
        &[
            uint(0xd7, 1),
            uint(0x73c5, 1),
            uint(0x83, 1),
            uint(0x9c, 0),
            uint(0x23e383, 40_000_000),
            element(0x22b59c, b"und"),
            element(0x86, b"V_MPEGH/ISO/HEVC"),
            element(0x63a2, config),
            mapping,
            video(),
        ],
    )
}

pub fn movie() -> Vec<u8> {
    let au = access_unit();
    let mut config = vec![
        1, 0x22, 0x20, 0, 0, 0, 0xb0, 0, 0, 0, 0, 0, 153, // Main 10, High tier 5.1
        0xf0, 0, 0xfc, 0xfd, 0xfa, 0xfa, 0x19, 0, 0x4f, 3,
    ];
    let mut block = vec![0x81, 0, 0, 0x80];
    let mut start = 0;
    for end in [
        find(&au, 33),
        find(&au, 34),
        find(&au, 39),
        find(&au, 20),
        find(&au, 62),
        au.len(),
    ] {
        let unit = &au[start + 4..end];
        let kind = unit[0] >> 1;
        if (32..=34).contains(&kind) {
            config.extend([0x80 | kind, 0, 1]);
            config.extend(u16::try_from(unit.len()).unwrap().to_be_bytes());
            config.extend_from_slice(unit);
        } else {
            block.extend(u32::try_from(unit.len()).unwrap().to_be_bytes());
            block.extend_from_slice(unit);
        }
        start = end;
    }
    let header = group(
        0x1a45dfa3,
        &[
            uint(0x4286, 1),
            uint(0x42f7, 1),
            uint(0x42f2, 4),
            uint(0x42f3, 8),
            element(0x4282, b"matroska"),
            uint(0x4287, 4),
            uint(0x4285, 2),
        ],
    );
    let info = group(
        0x1549a966,
        &[
            uint(0x2ad7b1, 1_000_000),
            element(0x4489, &40f64.to_be_bytes()),
            element(0x4d80, b"GMS fixtures 1"),
            element(0x5741, b"GMS fixtures 1"),
        ],
    );
    let mut segment = [info, element(0x1654ae6b, &track(&config))].concat();
    let position = group(0xb7, &[uint(0xf7, 1), uint(0xf1, segment.len() as u32)]);
    segment.extend(group(0x1f43b675, &[uint(0xe7, 0), element(0xa3, &block)]));
    segment.extend(element(
        0x1c53bb6b,
        &group(0xbb, &[uint(0xb3, 0), position]),
    ));
    [header, element(0x18538067, &segment)].concat()
}

#[test]
fn places_one_complete_static_sei_before_gray_and_the_rpu_after_it() {
    let source = hevc_vectors::gray().annex_b;
    let au = access_unit();
    assert_eq!(au.windows(3).filter(|w| *w == [0, 0, 1]).count(), 6);
    let slice = find(&source, 20);
    let sei = find(&au, 39);
    let idr = find(&au, 20);
    let rpu = find(&au, 62);
    assert_eq!(&au[..sei], &source[..slice]);
    assert!(au[idr..rpu] == source[slice..], "changed gray IDR");
    assert_eq!(&au[rpu + 4..], RPU);
    // Exact EBSP, including the escape in the 32-bit minimum luminance.
    assert_eq!(
        &au[sei + 4..idr],
        &[
            0x4e, 1, 137, 24, 0x21, 0x34, 0x9b, 0xaa, 0x19, 0x96, 0x08, 0xfc, 0x8a, 0x48, 0x39,
            0x08, 0x3d, 0x13, 0x40, 0x42, 0, 0x98, 0x96, 0x80, 0, 0, 3, 0, 1, 144, 4, 0, 100, 0,
            100, 0x80,
        ]
    );
}

fn check_mastering(entry: &[u8], sei: &[u8]) {
    let color = one(one(entry, 0xe0), 0x55b0);
    for siting in [0x55b7, 0x55b8] {
        assert_eq!(unsigned(one(color, siting)), 2);
    }
    let mastering = one(color, 0x55d0);
    let field = |id| f64::from_be_bytes(one(mastering, id).try_into().unwrap());
    // Match Matroska RGBW to the G, B, R and white-point pairs in the SEI.
    for (id, offset) in (0x55d1..).zip([12, 14, 4, 6, 8, 10, 16, 18]) {
        let value = unsigned(&sei[offset..offset + 2]);
        assert_eq!(field(id), value as f64 / 50_000.0);
    }
    assert_eq!(field(0x55d9), 1000.0);
    assert_eq!(field(0x55da), 0.0001);
}

#[test]
fn matroska_signals_hdr10_and_reconstructs_the_access_unit_at_pts_zero() {
    let file = movie();
    let info = gms_media::mkv::inspect(&mut std::io::Cursor::new(&file), 32_768)
        .expect("one readable UHD keyframe");
    assert_eq!(info.duration, Some(std::time::Duration::from_millis(40)));
    assert_eq!(info.seek_points.len(), 1);
    assert_eq!(info.seek_points[0].track, 1);
    assert!(info.seek_points[0].time.is_zero());
    assert_eq!(info.tracks.len(), 1);
    let track = &info.tracks[0];
    assert_eq!(track.number, 1);
    assert_eq!(track.codec.as_deref(), Some("V_MPEGH/ISO/HEVC"));
    let video = track.video.as_ref().unwrap();
    assert_eq!(
        (video.width, video.height, video.bit_depth),
        (Some(3840), Some(2160), Some(10))
    );
    assert_eq!(
        (video.primaries, video.transfer, video.matrix),
        (Some(9), Some(16), Some(9))
    );
    assert_eq!(video.full_range, Some(false));
    assert!(video.mastering_display);
    assert_eq!((video.max_cll, video.max_fall), (Some(100), Some(100)));
    assert_eq!(video.dolby_vision_profile, Some(8));

    let segment = one(&file, 0x18538067);
    let entry = one(one(segment, 0x1654ae6b), 0xae);
    let mapping = one(entry, 0x41e4);
    assert_eq!(one(mapping, 0x41e7), b"dvvC");
    let record = one(mapping, 0x41ed);
    assert_eq!(&record[..5], &[1, 0, 0x10, 0x3d, 0x10]);
    assert_eq!(&record[5..], &[0; 19]);
    let cluster = one(segment, 0x1f43b675);
    assert_eq!(unsigned(one(one(segment, 0x1549a966), 0x2ad7b1)), 1_000_000);
    assert_eq!(unsigned(one(entry, 0x23e383)), 40_000_000);
    assert_eq!(unsigned(one(cluster, 0xe7)), 0);
    let block = one(cluster, 0xa3);
    assert_eq!(&block[..4], &[0x81, 0, 0, 0x80]);
    let config = one(entry, 0x63a2);
    assert_eq!(config[1], 0x22);
    assert_eq!(config[21] & 3, 3);
    assert_eq!(config[22], 3);
    let mut arrays = &config[23..];
    let mut au = Vec::new();
    for kind in [32, 33, 34] {
        assert_eq!(&arrays[..3], &[0x80 | kind, 0, 1]);
        let len = unsigned(&arrays[3..5]);
        au.extend([0, 0, 0, 1]);
        au.extend_from_slice(&arrays[5..5 + len]);
        arrays = &arrays[5 + len..];
    }
    assert!(arrays.is_empty());
    let mut sample = &block[4..];
    for kind in [39, 20, 62] {
        let unit = nal(&mut sample);
        assert_eq!(&unit[..2], &[kind << 1, 1]);
        if kind == 39 {
            check_mastering(entry, unit);
        }
        au.extend([0, 0, 0, 1]);
        au.extend_from_slice(unit);
    }
    assert!(sample.is_empty());
    assert!(au == access_unit(), "Matroska changed the access unit");
}
