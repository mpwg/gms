// SPDX-License-Identifier: AGPL-3.0-or-later

//! Structural NALs isolate the container from picture and RPU processing.

use super::read;
use std::io::{Cursor, ErrorKind};

const VPS: &[u8] = &[
    64, 1, 12, 1, 255, 255, 34, 32, 0, 0, 3, 0, 176, 0, 0, 3, 0, 0, 3, 0, 153, 128,
];
const SPS: &[u8] = &[
    66, 1, 1, 34, 32, 0, 0, 3, 0, 176, 0, 0, 3, 0, 0, 3, 0, 153, 128,
];
const PPS: &[u8] = &[68, 1, 192, 128];
const SEI: &[u8] = &[78, 1, 4, 4, 0, 0, 3, 1, 85, 128];
const IDR: &[u8] = &[40, 1, 175, 0, 0, 3, 2, 128];
const RPU: &[u8] = &[124, 1, 25, 128];

// Two-byte EBML sizes on masters and variable-length fields.
fn element(id: u32, parts: &[&[u8]]) -> Vec<u8> {
    let payload = parts.concat();
    let size = 0x4000 | u16::try_from(payload.len()).unwrap();
    [
        &id.to_be_bytes()[id.leading_zeros() as usize / 8..],
        &size.to_be_bytes(),
        &payload,
    ]
    .concat()
}

fn document() -> Vec<u8> {
    with_light(100, 100)
}

fn with_light(max_cll: u16, max_fall: u16) -> Vec<u8> {
    let header = element(
        0x1a45dfa3,
        &[
            b"\x42\x86\x81\x01\x42\xf7\x81\x01\x42\xf2\x81\x04\x42\xf3\x81\x08",
            b"\x42\x82\x88matroska\x42\x87\x81\x04\x42\x85\x81\x02",
        ],
    );
    let info = element(
        0x1549a966,
        &[
            b"\x2a\xd7\xb1\x83\x0f\x42\x40\x44\x89\x88",
            &40f64.to_be_bytes(),
            b"\x4d\x80\x81X\x57\x41\x81Y",
        ],
    );
    let mut mastering = Vec::new();
    for (id, value) in (0x55d1..).zip([
        0.708_f64, 0.292, 0.17, 0.797, 0.131, 0.046, 0.3127, 0.329, 1000., 0.0001,
    ]) {
        mastering.extend(element(id, &[&value.to_be_bytes()]));
    }
    let colour = element(
        0x55b0,
        &[
            b"\x55\xb1\x81\x09\x55\xb2\x81\x0a\x55\xb7\x81\x02\x55\xb8\x81\x02",
            b"\x55\xb9\x81\x01\x55\xba\x81\x10\x55\xbb\x81\x09\x55\xbc\x82",
            &max_cll.to_be_bytes(),
            b"\x55\xbd\x82",
            &max_fall.to_be_bytes(),
            &element(0x55d0, &[&mastering]),
        ],
    );
    let video = element(
        0xe0,
        &[b"\x9a\x81\x02\xb0\x82\x0f\x00\xba\x82\x08\x70", &colour],
    );
    let private = element(
        0x63a2,
        &[
            &[
                1, 34, 32, 0, 0, 0, 176, 0, 0, 0, 0, 0, 153, 240, 0, 252, 253, 250, 250, 25, 0, 79,
                3,
            ],
            &[160, 0, 1, 0, 22],
            VPS,
            &[161, 0, 1, 0, 19],
            SPS,
            &[162, 0, 1, 0, 4],
            PPS,
        ],
    );
    let mapping = element(
        0x41e4,
        &[
            b"\x41\xe7\x84dvvC\x41\xed\x98",
            &[1, 0, 16, 61, 16],
            &[0; 19],
        ],
    );
    let track = element(
        0xae,
        &[
            b"\xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x01\x9c\x81\x00",
            b"\x23\xe3\x83\x84\x02\x62\x5a\x00\x22\xb5\x9c\x83und\x86\x90V_MPEGH/ISO/HEVC",
            &private,
            &mapping,
            &video,
        ],
    );
    let tracks = element(0x1654ae6b, &[&track]);
    let block = element(
        0xa3,
        &[
            &[0x81, 0, 0, 0x80],
            &[0, 0, 0, 10],
            SEI,
            &[0, 0, 0, 8],
            IDR,
            &[0, 0, 0, 4],
            RPU,
        ],
    );
    let cluster = element(0x1f43b675, &[b"\xe7\x81\x00", &block]);
    let offset = u32::try_from(info.len() + tracks.len()).unwrap();
    let pos = element(0xb7, &[b"\xf7\x81\x01\xf1\x84", &offset.to_be_bytes()]);
    let point = element(0xbb, &[b"\xb3\x81\x00", &pos]);
    let cues = element(0x1c53bb6b, &[&point]);
    [
        header,
        element(0x18538067, &[&info, &tracks, &cluster, &cues]),
    ]
    .concat()
}

#[test]
fn extracts_only_the_track_record_and_six_intact_nals_at_zero() {
    let mut input = Cursor::new(document());
    input.set_position(17);
    let source = read(&mut input).unwrap();
    assert_eq!(source.config[..5], [1, 0, 16, 61, 16]);
    assert_eq!(source.config[5..], [0; 19]);
    let mut expected = Vec::new();
    for nal in [VPS, SPS, PPS, SEI, IDR, RPU] {
        expected.extend([0, 0, 0, 1]);
        expected.extend(nal);
    }
    assert_eq!(source.annex_b, expected);
}

fn reject(file: &[u8]) {
    let error = read(&mut Cursor::new(file)).map(drop).unwrap_err();
    assert!(matches!(
        error.kind(),
        ErrorKind::InvalidData | ErrorKind::UnexpectedEof
    ));
}

fn reject_change(marker: &[u8], index: usize, value: u8) {
    let mut file = document();
    let mut positions = file
        .windows(marker.len())
        .enumerate()
        .filter(|(_, part)| *part == marker);
    let offset = positions.next().unwrap().0;
    assert!(positions.next().is_none());
    assert_ne!(file[offset + index], value);
    file[offset + index] = value;
    reject(&file);
}

#[test]
fn wrong_track_timing_colour_or_cue_is_not_a_valid_source() {
    reject_change(b"\x23\xe3\x83\x84", 7, 1);
    reject_change(&40f64.to_be_bytes(), 1, 0x45);
    reject_change(b"\xe7\x81\x00", 2, 1);
    reject_change(b"\xf1\x84", 2, 1);
    reject_change(b"\xb0\x82\x0f\x00", 3, 1);
    reject_change(b"\x55\xb7\x81\x02", 3, 1);
    reject_change(b"\x55\xba\x81\x10", 3, 1);
    reject_change(&1000f64.to_be_bytes(), 7, 1);
    for i in [0, 2, 3] {
        reject_change(&[0x81, 0, 0, 0x80, 0, 0, 0, 10], i, 0x82);
    }
}

#[test]
fn light_levels_are_returned_individually_within_the_mastering_range() {
    for (peak, average) in [(1, 1), (650, 252), (1000, 1), (1000, 1000)] {
        let source = read(&mut Cursor::new(with_light(peak, average))).unwrap();
        assert_eq!((source.max_cll, source.max_fall), (peak, average));
    }
    for (peak, average) in [(0, 0), (100, 0), (100, 101), (1001, 500)] {
        reject(&with_light(peak, average));
    }
}

#[test]
fn mismatched_hvcc_dv_mapping_and_embedded_start_codes_are_rejected() {
    reject_change(b"dvvC", 2, b'c');
    reject_change(b"\x41\xed\x98", 2, 0x97);
    reject_change(&[250, 250, 25, 0, 79, 3], 4, 78);
    reject_change(&[160, 0, 1, 0, 22], 2, 2);
    reject_change(SPS, 4, 0);
    reject_change(PPS, 0, 64);
    reject_change(SEI, 6, 1);
    reject_change(IDR, 2, 0x40);
    reject_change(RPU, 0, 0x28);
    reject_change(&[0, 0, 0, 8, 40, 1], 0, 255);
    reject_change(&[0, 0, 0, 4, 124, 1], 3, 3);
}

#[test]
fn malformed_emulation_prevention_cannot_enter_the_annex_b_sample() {
    reject_change(SEI, 6, 0);
    reject_change(SEI, 6, 2);
    reject_change(SEI, 7, 4);
    reject_change(RPU, 3, 0);
}

#[test]
fn refuses_every_truncation_trailing_data_or_unbounded_input() {
    let mut file = document();
    for length in 0..file.len() {
        reject(&file[..length]);
    }
    file.push(0);
    reject(&file);
    file.resize(4 * 1024 * 1024 + 1, 0);
    reject(&file);
}
