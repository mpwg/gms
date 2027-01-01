// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{FRAMES, HEIGHT, INTERVAL_MS, WIDTH, h264};

#[path = "single_track.rs"]
mod single_track;

pub(super) fn wrap(frames: impl Iterator<Item = Vec<u8>>) -> Vec<u8> {
    let data: Vec<_> = frames.collect();
    assert_eq!(data.len(), FRAMES as usize);
    single_track::wrap(
        single_track::Track {
            width: WIDTH,
            height: HEIGHT,
            interval_ms: INTERVAL_MS,
            file_type: b"isom\0\0\x02\0isomiso2avc1mp41",
            codec: b"avc1",
            extensions: &single_track::atom(b"avcC", &h264::configuration()),
        },
        data.into_iter(),
    )
}
