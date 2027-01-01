// SPDX-License-Identifier: AGPL-3.0-or-later

#[path = "av1_mp4/mod.rs"]
mod av1_mp4;
#[path = "../../../xtask/src/bin/fixtures/single_track.rs"]
mod single_track;
use av1_mp4::{RECORD, movie, samples};
use gms_media::{mp4, video::av1};
use std::io::Cursor;

#[test]
fn av1_configuration_reports_main_10_bit_separately_from_color_and_decode() {
    let data = movie(RECORD);
    let result = mp4::inspect(&mut Cursor::new(&data), 4096).unwrap();
    let track = &result.tracks[0];
    assert_eq!(track.codec.as_deref(), Some("av01"));
    assert_eq!(track.profile.as_deref(), Some("Main"));
    let v = track.video.as_ref().unwrap();
    assert_eq!(v.bit_depth, Some(10));
    assert_eq!(
        (v.primaries, v.transfer, v.matrix, v.full_range),
        (Some(9), Some(16), Some(9), Some(false))
    );
    assert_eq!(result.duration.unwrap().as_millis(), 120);
    let expected = samples();
    for (i, (s, entry)) in expected.iter().zip(&result.seek_points).enumerate() {
        let start = entry.offset as usize;
        assert_eq!(entry.time.as_millis(), i as u128 * 40);
        let sample = &data[start..start + s.len()];
        assert_eq!(sample, *s);
        let frame = av1::decode_hdr10(sample, entry.time.as_nanos() as i64 / 100).unwrap();
        assert_eq!(frame.pts, i as i64 * 400_000);
        assert_eq!(frame.y[0], [97, 326, 591][i]);
    }
    assert_eq!(result.seek_points.len(), 3);
}

#[test]
fn invalid_reserved_or_impossible_av1_configuration_cannot_establish_depth() {
    for record in [
        [0x01, 0x1f, 0x4e, 0],    // missing marker
        [0x82, 0x1f, 0x4e, 0],    // unknown version
        [0x81, 0x1f, 0x6e, 0],    // Main cannot have twelve bits
        [0x81, 0x1f, 0x2e, 0],    // twelve without high bit depth
        [0x81, 0x1f, 0x42, 0],    // Main cannot be 4:4:4
        [0x81, 0x1f, 0x4f, 0],    // reserved chroma sample position
        [0x81, 0x1f, 0x4e, 1],    // no initial presentation delay flag
        [0x81, 0x1f, 0x4e, 0x80], // reserved bits
    ] {
        let result = mp4::inspect(&mut Cursor::new(movie(&record)), 4096).unwrap();
        let track = &result.tracks[0];
        assert!(track.profile.is_none());
        assert_eq!(track.video.as_ref().unwrap().bit_depth, None);
    }
}
