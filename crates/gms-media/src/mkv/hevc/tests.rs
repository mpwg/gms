// SPDX-License-Identifier: AGPL-3.0-or-later

//! Byte-level controls for the prevalidated subset in contracts/media/hevc-mkv.md.

use super::{Sample, mux, units};
use std::io::{self, Cursor};

// Main 10, High tier 5.1. Preserve 00 00 03 sequences in both raw arrays.
const VPS: &[u8] = &[
    0x40, 1, 0x0c, 1, 255, 255, 0x22, 0x20, 0, 0, 3, 0, 0xb0, 0, 0, 3, 0, 0, 3, 0, 153, 0x80,
];
const SPS: &[u8] = &[
    0x42, 1, 1, 0x22, 0x20, 0, 0, 3, 0, 0xb0, 0, 0, 3, 0, 0, 3, 0, 153, 0x80,
];
const PPS: &[u8] = &[0x44, 1, 0xc0, 0x80];
const PREFIX: &[u8] = &[0x4e, 1, 4, 4, 0, 0, 3, 1, 0x55, 0x80];
const IDR: &[u8] = &[0x28, 1, 0xaf, 0, 0, 3, 2, 0x80];

fn annex(data: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, nal) in data.iter().enumerate() {
        if i % 2 == 0 {
            out.push(0);
        }
        out.extend([0, 0, 1]);
        out.extend_from_slice(nal);
    }
    out
}

fn sample(annex_b: &[u8], pts: i64) -> Sample<'_> {
    Sample {
        annex_b,
        pts,
        expected_bytes: annex_b.len(),
    }
}

#[test]
fn splitter_preserves_escaped_data_and_allows_non_picture_units() {
    let nals = [
        VPS,
        SPS,
        PPS,
        PREFIX,
        IDR,
        &[0x7c, 1, 0x80],
        &[0x50, 1, 0x80],
        &[0x02, 2, 0x80],
    ];
    let bytes = annex(&nals);
    assert_eq!(units(&bytes).unwrap(), nals);
}

#[test]
fn no_partial_result_on_missing_payload_or_invalid_nal_header() {
    for short in [
        &[][..],
        &[0],
        &[0, 0, 1],
        &[0, 0, 1, 0x28],
        &[0, 0, 1, 0x28, 1],
        IDR,
    ] {
        assert_eq!(units(short).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
    for nal in [&[][..], &[0x40, 1], &[0xc0, 1, 0x80], &[0x4e, 0, 0x80]] {
        assert_eq!(
            units(&annex(&[IDR, nal])).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    assert_eq!(
        units(&annex(&[IDR; 9])).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    let mut huge = annex(&[IDR]);
    huge.resize(4 * 1024 * 1024 + 1, 0x80);
    assert!(units(&huge).is_err());
}

#[test]
fn requires_an_exact_clock_and_the_original_byte_count() {
    let bytes = annex(&[VPS, SPS, PPS, IDR]);
    let first = sample(&bytes, 0);
    assert_eq!(mux(&[]).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert_eq!(
        mux(&[first; 9]).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    for pts in [-1, 0, 399_999, 400_001, i64::MAX] {
        assert_eq!(
            mux(&[first, sample(&bytes, pts)]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert_eq!(
        mux(&[sample(&bytes, 400_000)]).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    let mut truncated = first;
    truncated.expected_bytes += 1;
    assert_eq!(
        mux(&[truncated]).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
}

// Use the existing EBML reader to locate fields, with independent byte
// expectations for the HEVC payloads. No decoder or writer helpers.
fn fields(parent: &[u8], id: u32) -> Vec<&[u8]> {
    let mut cursor = Cursor::new(parent);
    let mut input = crate::mkv::Reader::new(&mut cursor, 4096);
    let mut range = 0..parent.len() as u64;
    let mut values = Vec::new();
    while let Some(element) = input.next(&mut range).unwrap() {
        if element.id == id {
            values.push(&parent[element.data.start as usize..element.data.end as usize]);
        }
    }
    values
}

fn one(parent: &[u8], id: u32) -> &[u8] {
    let matches = fields(parent, id);
    assert_eq!(matches.len(), 1, "expected one element {id:x}");
    matches[0]
}

#[test]
fn codec_private_carries_unescaped_profile_bits_and_intact_parameter_set_arrays() {
    let data = annex(&[VPS, SPS, PPS, IDR]);
    let result = mux(&[sample(&data, 0)]).unwrap();
    let segment = one(&result, 0x18538067);
    let track = one(one(segment, 0x1654ae6b), 0xae);
    assert_eq!(one(track, 0x86), b"V_MPEGH/ISO/HEVC");
    let colour = one(one(track, 0xe0), 0x55b0);
    for (field, code) in [
        (0x55b1, 9),
        (0x55b2, 10),
        (0x55b7, 2),
        (0x55b8, 2),
        (0x55b9, 1),
        (0x55ba, 16),
        (0x55bb, 9),
    ] {
        assert_eq!(one(colour, field), &[code]);
    }
    // Record version, profile/tier/compatibility, constraints, level,
    // segmentation, parallelism, 4:2:0, depth offsets, 25x256, CFR and arrays.
    let expected: &[u8] = &[
        1, 0x22, 0x20, 0, 0, 0, 0xb0, 0, 0, 0, 0, 0, 153, 0xf0, 0, 0xfc, 0xfd, 0xfa, 0xfa, 0x19, 0,
        0x4f, 3,
    ];
    let mut payload = one(track, 0x63a2);
    assert_eq!(&payload[..23], expected);
    payload = &payload[23..];
    for (header, nal) in [(0xa0, VPS), (0xa1, SPS), (0xa2, PPS)] {
        assert_eq!(&payload[..5], &[header, 0, 1, 0, nal.len() as u8]);
        assert_eq!(&payload[5..5 + nal.len()], nal);
        payload = &payload[5 + nal.len()..];
    }
    assert!(payload.is_empty());
}

#[test]
fn matching_main_tier_and_level_are_copied_from_the_stream() {
    let mut vps = VPS.to_vec();
    let mut sps = SPS.to_vec();
    vps[6] = 2;
    sps[3] = 2;
    vps[20] = 150;
    sps[17] = 150;
    let data = annex(&[&vps, &sps, PPS, IDR]);
    let result = mux(&[sample(&data, 0)]).unwrap();
    let track = one(one(one(&result, 0x18538067), 0x1654ae6b), 0xae);
    let configuration = one(track, 0x63a2);
    assert_eq!((configuration[1], configuration[12]), (2, 150));
}

#[test]
fn one_untouched_prefix_and_idr_only_on_their_own_timestamps() {
    let plain = annex(&[VPS, SPS, PPS, IDR]);
    let dynamic = annex(&[VPS, SPS, PPS, PREFIX, IDR]);
    let samples: [Sample<'_>; 8] =
        std::array::from_fn(|i| sample(if i == 1 { &dynamic } else { &plain }, i as i64 * 400_000));
    let result = mux(&samples).unwrap();
    let metadata = crate::mkv::inspect(&mut Cursor::new(&result), 16 * 1024).unwrap();
    assert_eq!(metadata.tracks.len(), 1);
    assert_eq!(metadata.duration.unwrap().as_millis(), 320);
    assert_eq!(metadata.seek_points.len(), 8);
    let expected_idr = [&[0, 0, 0, 8][..], IDR].concat();
    let with_prefix = [&[0, 0, 0, 10][..], PREFIX, &expected_idr].concat();
    let clusters = fields(one(&result, 0x18538067), 0x1f43b675);
    assert_eq!(clusters.len(), 8);
    for (i, cluster) in clusters.iter().enumerate() {
        let cue = &metadata.seek_points[i];
        assert_eq!(cue.time.as_millis(), i as u128 * 40);
        assert_eq!(cue.track, 1);
        assert_eq!(
            &result[cue.offset as usize..][..4],
            &[0x1f, 0x43, 0xb6, 0x75]
        );
        assert_eq!(
            fields(&result[cue.offset as usize..], 0x1f43b675)[0],
            *cluster
        );
        let time = one(cluster, 0xe7)
            .iter()
            .fold(0usize, |v, &b| v * 256 + usize::from(b));
        assert_eq!(time, i * 40);
        let block = one(cluster, 0xa3);
        assert_eq!(&block[..4], &[0x81, 0, 0, 0x80]);
        assert_eq!(
            &block[4..],
            if i == 1 { &with_prefix } else { &expected_idr }
        );
    }
}

#[test]
fn rejects_unknown_nal_layouts_and_switches_between_parameter_sets() {
    let valid = annex(&[VPS, SPS, PPS, IDR]);
    let mut oversized = vec![0x80; 65536];
    oversized[..2].copy_from_slice(&[0x44, 1]);
    let mut disagree = SPS.to_vec();
    disagree[3] = 0x21;
    for data in [
        annex(&[VPS, SPS, IDR]),
        annex(&[VPS, PPS, SPS, IDR]),
        annex(&[&VPS[..8], SPS, PPS, IDR]),
        annex(&[VPS, &SPS[..5], PPS, IDR]),
        annex(&[VPS, &disagree, PPS, IDR]),
        annex(&[VPS, SPS, &oversized, IDR]),
        annex(&[VPS, SPS, PPS, PREFIX, PREFIX, IDR]),
        annex(&[VPS, SPS, PPS, IDR, PREFIX]),
        annex(&[VPS, SPS, PPS, &[0x02, 1, 0xaf]]),
        annex(&[VPS, SPS, PPS, &[0x28, 2, 0xaf]]),
        annex(&[VPS, SPS, PPS, &[0x28, 1, 0x2f]]),
    ] {
        assert_eq!(
            mux(&[sample(&data, 0)]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    let changed = annex(&[VPS, SPS, &[0x44, 1, 0xc0, 0x40], IDR]);
    assert!(mux(&[sample(&valid, 0), sample(&changed, 400_000)]).is_err());
}
