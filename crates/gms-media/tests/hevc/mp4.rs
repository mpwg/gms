// SPDX-License-Identifier: AGPL-3.0-or-later

//! Video-only hvc1 reference with two UHD HDR10+ scenes.

use super::hevc_vectors;
use super::single_track::{self, Track, atom};

fn units(frame: &[u8]) -> Vec<&[u8]> {
    let offsets: Vec<_> = frame
        .windows(4)
        .enumerate()
        .filter_map(|(i, w)| (w == [0, 0, 0, 1]).then_some(i))
        .chain([frame.len()])
        .collect();
    offsets.windows(2).map(|w| &frame[w[0] + 4..w[1]]).collect()
}

pub fn movie() -> Vec<u8> {
    let pictures = hevc_vectors::scenes();
    let frames = pictures.each_ref().map(|p| units(&p.annex_b));
    let mut config = vec![
        1, 0x22, 0x20, 0, 0, 0, 0xb0, 0, 0, 0, 0, 0, 153, // Main 10, High tier 5.1
        0xf0, 0, 0xfc, 0xfd, 0xfa, 0xfa, 0x19, 0, 0x4f, 3,
    ];
    for (array, nal) in (0xa0..=0xa2).zip(&frames[0][..3]) {
        config.extend([array, 0, 1]);
        config.extend((nal.len() as u16).to_be_bytes());
        config.extend_from_slice(nal);
    }
    let extensions = [
        atom(b"hvcC", &config),
        atom(b"colr", b"nclx\0\x09\0\x10\0\x09\0"),
    ]
    .concat();
    let track = Track {
        width: 3840,
        height: 2160,
        interval_ms: 40,
        file_type: b"iso6\0\0\0\x01iso6hvc1mp41",
        codec: b"hvc1",
        extensions: &extensions,
    };
    single_track::wrap(
        track,
        frames.iter().map(|frame| {
            assert_eq!(frame.len(), 5);
            assert_eq!(&frame[..3], &frames[0][..3]);
            let mut sample = Vec::new();
            for nal in &frame[3..] {
                sample.extend((nal.len() as u32).to_be_bytes());
                sample.extend_from_slice(nal);
            }
            sample
        }),
    )
}
