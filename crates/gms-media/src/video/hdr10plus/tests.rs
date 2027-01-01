// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{Metadata, parse};

// Unescaped registration and uniform scene from contracts/media/hdr10plus.md.
const SCENE: [u8; 52] = [
    0x04, 0x31, 0xb5, 0x00, 0x3c, 0x00, 0x01, 0x04, 0x01, 0x40, 0x00, 0x00, 0x00, 0x4e, 0x20, 0x13,
    0x88, 0x03, 0xe8, 0x09, 0xc4, 0x24, 0x08, 0x9c, 0x40, 0x28, 0x00, 0x00, 0x50, 0x03, 0xfc, 0xc8,
    0x9c, 0x41, 0x90, 0x9c, 0x42, 0x58, 0x9c, 0x42, 0xd0, 0x9c, 0x42, 0xf8, 0x9c, 0x43, 0x18, 0x9c,
    0x40, 0x00, 0x00, 0x80,
];

fn escape(raw: &[u8]) -> Vec<u8> {
    let mut nal = vec![0x4e, 1];
    for &byte in raw {
        if byte <= 3 && nal.ends_with(&[0, 0]) {
            nal.push(3);
        }
        nal.push(byte);
    }
    nal
}

fn set(raw: &mut [u8], start: usize, width: usize, value: u32) {
    // Bit zero is the first bit following the application version.
    for i in 0..width {
        let pos = 9 * 8 + start + i;
        let mask = 1 << (7 - pos % 8);
        if value >> (width - i - 1) & 1 == 1 {
            raw[pos / 8] |= mask;
        } else {
            raw[pos / 8] &= !mask;
        }
    }
}

#[test]
fn profile_a_preserves_measured_colors_and_version_one_distribution() {
    assert_eq!(
        parse(&escape(&SCENE)).unwrap(),
        Metadata {
            maxscl: [10_000, 5_000, 2_000],
            average_maxrgb: 10_000,
            distribution_values: [
                10_000, 0, 255, 10_000, 10_000, 10_000, 10_000, 10_000, 10_000
            ],
        }
    );
    let mut unknown_peak = SCENE;
    for start in [30, 47, 64] {
        set(&mut unknown_peak, start, 17, 0);
    }
    let parsed = parse(&escape(&unknown_peak)).unwrap();
    assert_eq!(parsed.maxscl, [0; 3]);
    assert_eq!(parsed.average_maxrgb, 10_000);
}

#[test]
fn maximum_allowed_level_contains_an_escaped_literal_three() {
    let mut raw = SCENE;
    for offset in [30, 81, 109, 181, 205, 229, 253, 277, 301] {
        set(&mut raw, offset, 17, 100_000);
    }
    let nal = escape(&raw);
    assert!(nal.windows(4).any(|w| w == [0, 0, 3, 3]));
    let metadata = parse(&nal).unwrap();
    assert_eq!(metadata.maxscl, [100_000, 5_000, 2_000]);
    assert_eq!(metadata.average_maxrgb, 100_000);
    assert_eq!(metadata.distribution_values[8], 100_000);
}

#[test]
fn only_one_complete_prefix_message_with_the_expected_registration_is_accepted() {
    let nal = escape(&SCENE);
    for end in 0..nal.len() {
        assert!(parse(&nal[..end]).is_err(), "truncated at {end}");
    }
    for index in 0..11 {
        let mut wrong = nal.clone();
        wrong[index] ^= 1;
        assert!(
            parse(&wrong).is_err(),
            "registration or framing byte {index}"
        );
    }
    let mut wrong = SCENE;
    *wrong.last_mut().unwrap() = 0;
    assert!(parse(&escape(&wrong)).is_err());
    let doubled = [&SCENE[..SCENE.len() - 1], &SCENE].concat();
    assert!(parse(&escape(&doubled)).is_err());
    assert!(parse(&[&[0, 0, 1][..], &nal].concat()).is_err());
}

#[test]
fn malformed_escape_sequences_are_never_treated_as_payload() {
    let nal = escape(&SCENE);
    let epb = nal.windows(3).position(|w| w == [0, 0, 3]).unwrap() + 2;
    let mut missing = nal.clone();
    missing.remove(epb);
    assert!(parse(&missing).is_err());
    let mut unnecessary = nal.clone();
    unnecessary[epb + 1] = 4;
    assert!(parse(&unnecessary).is_err());
    let mut trailing = nal;
    trailing.extend_from_slice(&[0, 0, 3]);
    assert!(parse(&trailing).is_err());
}

#[test]
fn out_of_range_or_inconsistent_statistics_and_unsupported_tools_fail() {
    for (offset, width, value) in [
        (0, 2, 2),
        (2, 27, 1),
        (29, 1, 1),
        (30, 17, 100_001),
        (47, 17, 100_001),
        (64, 17, 100_001),
        (81, 17, 10_001),
        (98, 4, 8),
        (102, 7, 0),
        (109, 17, 10_001),
        (133, 17, 1),
        (157, 17, 254),
        (181, 17, 9_999),
        (301, 17, 100_001),
        (318, 10, 1),
        (328, 1, 1),
        (329, 1, 1),
        (330, 1, 1),
        (335, 1, 1),
    ] {
        let mut wrong = SCENE;
        set(&mut wrong, offset, width, value);
        assert!(
            parse(&escape(&wrong)).is_err(),
            "accepted {value} at bit {offset}"
        );
    }
}
