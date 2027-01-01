// SPDX-License-Identifier: AGPL-3.0-or-later

//! Synthetic BT.709 reference panels, reproduced in contracts/media/av1.md.

use gms_media::video::av1::{ChromaPosition, decode};

const A: [u8; 3] = [32, 96, 160];
const B: [u8; 3] = [80, 144, 72];
const C: [u8; 3] = [160, 172, 212];
const D: [u8; 3] = [224, 128, 128];

#[test]
fn three_independent_uhd_pictures_preserve_all_samples_and_timestamps() {
    let units = [
        (
            include_bytes!("../../../contracts/media/av1/0.obu").as_slice(),
            0,
            [A, B, C, D],
        ),
        (
            include_bytes!("../../../contracts/media/av1/1.obu").as_slice(),
            400_000,
            [B, C, D, A],
        ),
        (
            include_bytes!("../../../contracts/media/av1/2.obu").as_slice(),
            800_000,
            [C, D, A, B],
        ),
    ];
    for (unit, pts, expected) in units {
        let picture = decode(unit, pts).unwrap();
        assert_eq!(
            (picture.width, picture.height, picture.pts),
            (3840, 2160, pts)
        );
        assert_eq!(picture.chroma_position, ChromaPosition::Unknown);
        for (c, plane) in [&picture.y, &picture.cb, &picture.cr]
            .into_iter()
            .enumerate()
        {
            let step = if c == 0 { 1 } else { 2 };
            assert_eq!(plane.len(), 3840 * 2160 / (step * step));
            for (row, line) in plane.chunks_exact(3840 / step).enumerate() {
                let i = if row < 1088 / step { 0 } else { 2 };
                let (left, right) = line.split_at(1920 / step);
                assert!(
                    left.iter().all(|&v| v == expected[i][c]),
                    "PTS {pts} plane {c} row {row} left"
                );
                assert!(
                    right.iter().all(|&v| v == expected[i + 1][c]),
                    "PTS {pts} plane {c} row {row} right"
                );
            }
        }
    }
}
