// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hand-authored #74 SUP records. See contracts/media/pgs.md for the
//! independent per-pixel reference and public field descriptions.

use super::example::{FIRST, OBJECT, PALETTE, WINDOW, visible};
use super::*;
use crate::{
    subtitle::{Format, sidecar},
    video::hdr::SdrColor,
};

const WIDTH: usize = 1280;
const HEIGHT: usize = 720;
const SECOND: [u8; 19] = [
    5, 0, 2, 208, 0x10, 0, 2, 0x80, 0, 2, 1, 0, 7, 0, 0, 0, 9, 0, 5, // ordinary, at (9, 5)
];

fn clear(pts: u32, number: u8) -> Vec<u8> {
    example::clear(pts, number, &FIRST)
}

fn sample() -> Vec<u8> {
    [
        visible(90_000, &FIRST, &WINDOW, &PALETTE, &OBJECT),
        clear(180_000, 1),
        visible(
            270_000,
            &SECOND,
            &WINDOW,
            &[2, 0, 0, 16, 128, 128, 0, 1, 200, 96, 160, 255],
            &[
                0, 7, 0, 0xc0, 0, 0, 14, 0, 2, 0, 2, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0,
            ],
        ),
        clear(360_000, 3),
    ]
    .concat()
}

fn black(pts: i64) -> Frame8 {
    Frame8 {
        width: WIDTH,
        height: HEIGHT,
        pts,
        color: SdrColor::Bt709Limited,
        y: vec![16; WIDTH * HEIGHT],
        cb: vec![128; WIDTH * HEIGHT / 4],
        cr: vec![128; WIDTH * HEIGHT / 4],
    }
}

fn first_symbol(pts: i64) -> Frame8 {
    let mut expected = black(pts);
    let top = 2 * WIDTH + 2;
    expected.y[top..top + 4].copy_from_slice(&[80, 80, 110, 16]);
    let bottom = 3 * WIDTH + 2;
    expected.y[bottom..bottom + 4].copy_from_slice(&[80, 80, 16, 110]);
    let chroma = WIDTH / 2 + 1;
    expected.cb[chroma..chroma + 2].copy_from_slice(&[96, 136]);
    expected.cr[chroma..chroma + 2].copy_from_slice(&[176, 124]);
    expected
}

#[test]
fn shared_server_sample_contains_one_forced_picture() {
    let track = parse(&example::example()).unwrap();
    assert!(track.picture_at(4_999_999).is_none());
    let object = track.picture_at(5_000_000).unwrap();
    assert!(object.forced);
    assert_eq!(
        (object.x, object.y, object.width, object.height),
        (2, 2, 4, 2)
    );
    assert!(track.picture_at(14_999_999).is_some());
    assert!(track.picture_at(15_000_000).is_none());
    let source = Frame8 {
        width: 64,
        height: 48,
        pts: 5_000_000,
        color: SdrColor::Bt709Limited,
        y: vec![16; 64 * 48],
        cb: vec![128; 64 * 48 / 4],
        cr: vec![128; 64 * 48 / 4],
    };
    let frame = track.burn(&source, true).unwrap();
    assert_eq!(&frame.y[130..134], &[80, 80, 110, 16]);
}

#[test]
fn forced_sidecar_and_per_object_forced_filter_are_independent() {
    let sidecar = sidecar("Amber.mkv", "Amber.fr.forced.sup").unwrap();
    assert_eq!(sidecar.format, Format::Pgs);
    assert!(sidecar.forced);
    let bytes = sample();
    let track = parse(&bytes).unwrap();
    let object = track.picture_at(10_000_000).unwrap();
    assert!(object.forced);
    assert_eq!(
        (object.x, object.y, object.width, object.height),
        (2, 2, 4, 2)
    );
    assert!(!track.picture_at(30_000_000).unwrap().forced);
    assert!(track.burn(&black(15_000_000), true).unwrap() == first_symbol(15_000_000));
    let later = black(35_000_000);
    assert!(track.burn(&later, true).unwrap() == later);
    assert_eq!(bytes, sample());
}

#[test]
fn position_opacity_and_half_open_interval_match_the_reference() {
    let track = parse(&sample()).unwrap();
    for pts in [9_999_999, 20_000_000, 40_000_000] {
        let frame = black(pts);
        assert!(track.picture_at(pts).is_none());
        assert!(
            track.burn(&frame, false).unwrap() == frame,
            "unexpected subtitle at {pts}"
        );
    }
    for pts in [10_000_000, 15_000_000, 19_999_999] {
        let actual = track.burn(&black(pts), false).unwrap();
        assert!(actual == first_symbol(pts), "wrong first symbol at {pts}");
    }
}

#[test]
fn backward_seek_restores_only_the_first_object_and_palette() {
    let track = parse(&sample()).unwrap();
    let mut expected = black(35_000_000);
    for (x, y) in [(10, 5), (9, 6)] {
        expected.y[y * WIDTH + x] = 200;
        let index = y / 2 * (WIDTH / 2) + x / 2;
        expected.cb[index] = 136;
        expected.cr[index] = 120;
    }
    assert!(track.burn(&black(35_000_000), false).unwrap() == expected);
    assert!(track.burn(&black(15_000_000), false).unwrap() == first_symbol(15_000_000));
}

#[test]
fn replacement_then_zero_window_clear_never_reveals_the_previous_picture() {
    let data = [
        visible(90_000, &FIRST, &WINDOW, &PALETTE, &OBJECT),
        visible(180_000, &SECOND, &WINDOW, &PALETTE, &OBJECT),
        example::segment(270_000, 0x16, &[5, 0, 2, 208, 0x10, 0, 3, 0, 0, 2, 0]),
        example::segment(270_000, 0x17, &[0]),
        example::segment(270_000, 0x80, &[]),
    ]
    .concat();
    let track = parse(&data).unwrap();
    assert!(track.picture_at(19_999_999).unwrap().forced);
    assert_eq!(track.picture_at(20_000_000).unwrap().x, 9);
    let source = black(20_000_000);
    assert!(track.burn(&source, true).unwrap() == source);
    assert!(track.picture_at(30_000_000).is_none());
    reject(&FIRST, &[0], &PALETTE, &OBJECT, io::ErrorKind::InvalidData);
}

#[test]
fn long_runs_and_fractional_tick_boundaries_preserve_the_first_active_tick() {
    let mut bytes = visible(
        1,
        &FIRST,
        &[],
        &PALETTE,
        &[
            0, 7, 0, 0xc0, 0, 0, 13, 0, 128, 0, 1, 0, 0x40, 64, 0, 0xc0, 64, 1, 0, 0,
        ],
    );
    bytes.extend(clear(2, 1));
    let track = parse(&bytes).unwrap();
    assert!(track.picture_at(111).is_none());
    assert!(track.picture_at(112).is_some());
    assert!(track.picture_at(222).is_some());
    assert!(track.picture_at(223).is_none());
    let frame = track.burn(&black(112), false).unwrap();
    assert_eq!(&frame.y[2 * WIDTH + 2..2 * WIDTH + 66], &[16; 64]);
    assert_eq!(&frame.y[2 * WIDTH + 66..2 * WIDTH + 130], &[80; 64]);
}

fn reject(pcs: &[u8], window: &[u8], palette: &[u8], object: &[u8], expected: io::ErrorKind) {
    let mut data = visible(90_000, pcs, window, palette, object);
    data.extend(clear(180_000, 1));
    assert_eq!(parse(&data).unwrap_err().kind(), expected);
}

#[test]
fn bad_lengths_runs_and_palette_references_reject_the_whole_track() {
    let invalid = io::ErrorKind::InvalidData;
    let mut data = sample();
    data.pop();
    assert_eq!(parse(&data).unwrap_err().kind(), invalid);
    for (index, value) in [
        (1, 9),     // unreferenced object
        (6, 18),    // incorrect data length
        (8, 0),     // empty object
        (12, 0x80), // zero-length color run
        (12, 0x85), // crosses a row
        (12, 0x81), // short row
        (13, 99),   // absent palette entry
        (25, 1),    // missing final end-of-line
    ] {
        let mut bad = OBJECT;
        bad[index] = value;
        reject(&FIRST, &WINDOW, &PALETTE, &bad, invalid);
    }
    let mut duplicate = PALETTE;
    duplicate[12] = 1;
    reject(&FIRST, &WINDOW, &duplicate, &OBJECT, invalid);
    let mut mismatch = PALETTE;
    mismatch[0] = 1;
    reject(&FIRST, &WINDOW, &mismatch, &OBJECT, invalid);
    let mut overrun = OBJECT;
    overrun[12..15].copy_from_slice(&[0xff, 0xff, 1]); // 16,383 pixels in a 4-pixel row
    reject(&FIRST, &WINDOW, &PALETTE, &overrun, invalid);
    let mut non_narrow = PALETTE;
    non_narrow[8] = 236;
    reject(
        &FIRST,
        &WINDOW,
        &non_narrow,
        &OBJECT,
        io::ErrorKind::Unsupported,
    );
}

#[test]
fn refuses_cropping_fragmentation_and_out_of_window_coordinates() {
    let mut cropped = FIRST;
    cropped[14] = 0x80;
    reject(
        &cropped,
        &WINDOW,
        &PALETTE,
        &OBJECT,
        io::ErrorKind::Unsupported,
    );
    let mut fragment = OBJECT;
    fragment[3] = 0x80;
    reject(
        &FIRST,
        &WINDOW,
        &PALETTE,
        &fragment,
        io::ErrorKind::Unsupported,
    );
    let mut outside = FIRST;
    outside[16] = 31;
    reject(
        &outside,
        &WINDOW,
        &PALETTE,
        &OBJECT,
        io::ErrorKind::InvalidData,
    );
    let mut missing = FIRST;
    missing[13] = 1;
    reject(
        &missing,
        &WINDOW,
        &PALETTE,
        &OBJECT,
        io::ErrorKind::InvalidData,
    );
}

#[test]
fn no_open_ended_duplicate_or_reversed_compositions() {
    let open = visible(10, &FIRST, &WINDOW, &PALETTE, &OBJECT);
    for mut bytes in [vec![], clear(10, 1), clear(9, 1)] {
        let mut data = open.clone();
        data.append(&mut bytes);
        assert_eq!(parse(&data).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}

#[test]
fn invalid_or_differently_sized_frame_is_never_indexed() {
    let track = parse(&sample()).unwrap();
    let mut frame = black(10_000_000);
    frame.y.pop();
    assert!(track.burn(&frame, false).is_err());
    let mut frame = black(0);
    frame.width = usize::MAX;
    assert!(track.burn(&frame, false).is_err());
}
