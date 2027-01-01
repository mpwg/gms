// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{ChromaPosition, preflight};

// Offsets are specific to the independently generated test unit. Its
// delimiter occupies 0..2, sequence header 2..19 and frame OBU 19..338.
const UNIT: &[u8] = include_bytes!("../../../../../contracts/media/av1/0.obu");

#[test]
fn hdr10_requires_ten_bit_limited_pq_and_bt2020_before_decode() {
    let unit = include_bytes!("../../../../../contracts/media/av1-hdr/0.obu");
    assert_eq!(
        preflight(unit).unwrap().chroma_position,
        ChromaPosition::Colocated
    );
    for (offset, mask, change) in [
        (14, 0x40, "8-bit PQ"),
        (14, 0x20, "monochrome"),
        (14, 0x10, "implicit color"),
        (15, 0x80, "BT.709 primaries"),
        (16, 0x20, "HLG"),
        (17, 0x30, "constant luminance"),
        (17, 0x08, "full range"),
        (17, 0x02, "reserved chroma position"),
    ] {
        let mut changed = *unit;
        changed[offset] ^= mask;
        assert!(preflight(&changed).is_err(), "{change}");
    }
}

#[test]
fn framing_requires_one_complete_sequence_and_frame_with_no_extra_units() {
    assert!(preflight(UNIT).is_ok());
    assert!(preflight(&UNIT[2..]).is_ok());
    for end in 0..UNIT.len() {
        assert!(preflight(&UNIT[..end]).is_err(), "truncation at {end}");
    }
    for invalid in [
        UNIT[19..].to_vec(),
        [&UNIT[..19], &UNIT[2..]].concat(),
        [&UNIT[..2], UNIT].concat(),
        [UNIT, &UNIT[19..]].concat(),
        [UNIT, UNIT].concat(),
        [UNIT, &[0x12, 0]].concat(),
        [&UNIT[..3], &[0x8f, 0], &UNIT[4..]].concat(),
        [&UNIT[..20], &[0xbc, 0x82, 0], &UNIT[22..]].concat(),
        [&UNIT[..20], &[0xff, 0xff, 0xff, 0xff, 0x7f], &UNIT[22..]].concat(),
        [&UNIT[..20], &[1, 0x10]].concat(),
    ] {
        assert!(preflight(&invalid).is_err());
    }
}

#[test]
fn valid_framing_cannot_bypass_the_four_mib_cap() {
    let mut oversized = UNIT[..20].to_vec();
    // Exactly 4 MiB of payload, plus framing.
    oversized.extend([0x80, 0x80, 0x80, 0x02]);
    oversized.extend_from_slice(&UNIT[22..]);
    oversized.resize(24 + (4 << 20), 0);
    assert!(preflight(&oversized).is_err());
}

#[test]
fn untrusted_header_changes_fail_before_pixel_decoding() {
    for (offset, mask, change) in [
        (2, 0x80, "forbidden bit"),
        (2, 0x01, "reserved bit"),
        (2, 0x04, "extension"),
        (2, 0x02, "no explicit size"),
        (4, 0x20, "profile"),
        (9, 0x40, "width above 3840"),
        (10, 0x10, "height above 2160"),
        (15, 0x20, "primaries"),
        (16, 0x20, "transfer"),
        (17, 0x20, "matrix"),
        (17, 0x08, "full range"),
        (17, 0x06, "reserved chroma position"),
        (18, 0x80, "film grain"),
        (18, 0x01, "invalid trailing bits"),
        (22, 0x80, "show existing frame"),
        (22, 0x20, "inter frame"),
        (22, 0x10, "hidden picture"),
        (22, 0x04, "size override"),
        (23, 0x08, "render size override"),
        (23, 0x01, "extra tile columns"),
    ] {
        let mut changed = UNIT.to_vec();
        changed[offset] ^= mask;
        assert!(preflight(&changed).is_err(), "{change}");
    }
}

#[test]
fn chroma_siting_follows_the_sequence_header() {
    for (field, expected) in [
        (0, ChromaPosition::Unknown),
        (2, ChromaPosition::Vertical),
        (4, ChromaPosition::Colocated),
    ] {
        let mut data = UNIT.to_vec();
        data[17] |= field;
        assert_eq!(preflight(&data).unwrap().chroma_position, expected);
    }
}

#[test]
fn hdr10_output_must_match_the_header_and_fit_ten_bits() {
    let mut output = filmcraft_av1::Picture {
        width: 2,
        height: 2,
        pts: 7,
        bit_depth: 10,
        subsampling_x: 1,
        subsampling_y: 1,
        mono_chrome: false,
        planes: [vec![97; 4], vec![497], vec![1023]],
        color_primaries: 9,
        transfer_characteristics: 16,
        matrix_coefficients: 9,
        full_range: false,
        draft: false,
    };
    let convert = |frame| {
        super::finish(
            frame,
            super::Layout {
                width: 2,
                height: 2,
                chroma_position: ChromaPosition::Colocated,
                signal: super::Signal::Hdr10,
            },
            7,
        )
    };
    assert!(convert(output.clone()).is_ok());
    output.planes[2][0] = 1024;
    assert!(convert(output.clone()).is_err());
    output.planes[2][0] = 514;
    output.transfer_characteristics = 18;
    assert!(convert(output.clone()).is_err());
    output.transfer_characteristics = 16;
    output.bit_depth = 12;
    assert!(convert(output).is_err());
}

#[test]
fn incomplete_or_incompatible_decoder_output_never_becomes_a_picture() {
    let output = filmcraft_av1::Picture {
        width: 2,
        height: 2,
        pts: 7,
        bit_depth: 8,
        subsampling_x: 1,
        subsampling_y: 1,
        mono_chrome: false,
        planes: [vec![16; 4], vec![128], vec![128]],
        color_primaries: 1,
        transfer_characteristics: 1,
        matrix_coefficients: 1,
        full_range: false,
        draft: false,
    };
    let convert = |frame| {
        super::finish(
            frame,
            super::Layout {
                width: 2,
                height: 2,
                chroma_position: ChromaPosition::Unknown,
                signal: super::Signal::Bt709,
            },
            7,
        )
    };
    assert!(convert(output.clone()).is_ok());
    for changed in [
        filmcraft_av1::Picture {
            draft: true,
            ..output.clone()
        },
        filmcraft_av1::Picture {
            pts: 8,
            ..output.clone()
        },
        filmcraft_av1::Picture {
            full_range: true,
            ..output.clone()
        },
        filmcraft_av1::Picture {
            planes: [vec![16; 4], vec![256], vec![128]],
            ..output.clone()
        },
        filmcraft_av1::Picture {
            planes: [vec![16; 4], vec![], vec![128]],
            ..output
        },
    ] {
        assert!(convert(changed).is_err());
    }
}
