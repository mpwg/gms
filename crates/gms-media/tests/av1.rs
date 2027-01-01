// SPDX-License-Identifier: AGPL-3.0-or-later

//! Synthetic BT.709 and PQ panels. See contracts/media/av1.md and av1-hdr.md.

use gms_media::video::av1::{ChromaPosition, decode, decode_hdr10};

fn check_planes<T: PartialEq>(planes: [&[T]; 3], expected: [[T; 3]; 4], pts: i64) {
    for (c, plane) in planes.into_iter().enumerate() {
        let step = if c == 0 { 1 } else { 2 };
        assert_eq!(plane.len(), 3840 * 2160 / (step * step));
        for (row, line) in plane.chunks_exact(3840 / step).enumerate() {
            let i = if row < 1088 / step { 0 } else { 2 };
            let (left, right) = line.split_at(1920 / step);
            assert!(
                left.iter().all(|v| *v == expected[i][c]),
                "PTS {pts} plane {c} row {row} left"
            );
            assert!(
                right.iter().all(|v| *v == expected[i + 1][c]),
                "PTS {pts} plane {c} row {row} right"
            );
        }
    }
}

#[test]
fn hdr10_keyframes_preserve_all_ten_bits_in_each_plane_and_timestamps() {
    let a = [97, 497, 514];
    let b = [326, 600, 419];
    let c = [591, 450, 613];
    let d = [904, 511, 512];
    let units = [
        (
            include_bytes!("../../../contracts/media/av1-hdr/0.obu").as_slice(),
            0,
            [a, b, c, d],
        ),
        (
            include_bytes!("../../../contracts/media/av1-hdr/1.obu").as_slice(),
            400_000,
            [b, c, d, a],
        ),
        (
            include_bytes!("../../../contracts/media/av1-hdr/2.obu").as_slice(),
            800_000,
            [c, d, a, b],
        ),
    ];
    for (unit, pts, expected) in units {
        let picture = decode_hdr10(unit, pts).unwrap();
        assert_eq!(
            (picture.width, picture.height, picture.pts),
            (3840, 2160, pts)
        );
        assert_eq!(picture.chroma_position, ChromaPosition::Colocated);
        check_planes([&picture.y, &picture.cb, &picture.cr], expected, pts);
    }
}

#[test]
fn color_profiles_are_not_interchangeable() {
    assert!(decode(include_bytes!("../../../contracts/media/av1-hdr/0.obu"), 0).is_err());
    assert!(decode_hdr10(include_bytes!("../../../contracts/media/av1/0.obu"), 0).is_err());
}

#[test]
fn three_independent_uhd_pictures_preserve_all_samples_and_timestamps() {
    let a = [32, 96, 160];
    let b = [80, 144, 72];
    let c = [160, 172, 212];
    let d = [224, 128, 128];
    let units = [
        (
            include_bytes!("../../../contracts/media/av1/0.obu").as_slice(),
            0,
            [a, b, c, d],
        ),
        (
            include_bytes!("../../../contracts/media/av1/1.obu").as_slice(),
            400_000,
            [b, c, d, a],
        ),
        (
            include_bytes!("../../../contracts/media/av1/2.obu").as_slice(),
            800_000,
            [c, d, a, b],
        ),
    ];
    for (unit, pts, expected) in units {
        let picture = decode(unit, pts).unwrap();
        assert_eq!(
            (picture.width, picture.height, picture.pts),
            (3840, 2160, pts)
        );
        assert_eq!(picture.chroma_position, ChromaPosition::Unknown);
        check_planes([&picture.y, &picture.cb, &picture.cr], expected, pts);
    }
}
