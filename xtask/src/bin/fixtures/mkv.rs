// SPDX-License-Identifier: AGPL-3.0-or-later

//! RFC 8794 EBML, RFC 9559 Matroska and the Matroska V_MPEG4/ISO/AVC mapping.
//! Each cluster starts with one keyframe. Cue positions are segment-relative.

use super::{FRAMES, HEIGHT, INTERVAL_MS, WIDTH, h264};

fn element(id: u32, data: &[u8]) -> Vec<u8> {
    let tag = id.to_be_bytes();
    let len = data.len();
    let width = (1..=4)
        .find(|n| len < (1 << (7 * n)) - 1)
        .expect("small fixture");
    let size = (len | (1 << (7 * width))).to_be_bytes();
    [
        &tag[id.leading_zeros() as usize / 8..],
        &size[size.len() - width..],
        data,
    ]
    .concat()
}

fn uint(id: u32, value: u32) -> Vec<u8> {
    let start = (value.leading_zeros() as usize / 8).min(3);
    element(id, &value.to_be_bytes()[start..])
}

fn header() -> Vec<u8> {
    element(
        0x1a45dfa3,
        &[
            uint(0x4286, 1),
            uint(0x42f7, 1),
            uint(0x42f2, 4),
            uint(0x42f3, 8),
            element(0x4282, b"matroska"),
            uint(0x4287, 4),
            uint(0x4285, 2),
        ]
        .concat(),
    )
}

fn info() -> Vec<u8> {
    let duration = f64::from(FRAMES * INTERVAL_MS);
    element(
        0x1549a966,
        &[
            uint(0x2ad7b1, 1_000_000),
            element(0x4489, &duration.to_be_bytes()),
            element(0x4d80, b"GMS fixtures 1"),
            element(0x5741, b"GMS fixtures 1"),
        ]
        .concat(),
    )
}

fn tracks() -> Vec<u8> {
    let video = element(0xe0, &[uint(0xb0, WIDTH), uint(0xba, HEIGHT)].concat());
    let entry = [
        uint(0xd7, 1),
        uint(0x73c5, 1),
        uint(0x83, 1),
        uint(0x9c, 0), // no lacing
        uint(0x23e383, INTERVAL_MS * 1_000_000),
        element(0x22b59c, b"und"),
        element(0x86, b"V_MPEG4/ISO/AVC"),
        element(0x63a2, &h264::configuration()),
        video,
    ]
    .concat();
    element(0x1654ae6b, &element(0xae, &entry))
}

fn cues(mut offset: usize, clusters: &[Vec<u8>]) -> Vec<u8> {
    let mut entries = Vec::new();
    for (index, cluster) in clusters.iter().enumerate() {
        let time = uint(0xb3, index as u32 * INTERVAL_MS);
        let location = element(0xf1, &(offset as u32).to_be_bytes());
        let positions = element(0xb7, &[uint(0xf7, 1), location].concat());
        entries.extend(element(0xbb, &[time, positions].concat()));
        offset += cluster.len();
    }
    element(0x1c53bb6b, &entries)
}

pub(super) fn wrap(frames: impl Iterator<Item = Vec<u8>>) -> Vec<u8> {
    let clusters: Vec<_> = frames
        .enumerate()
        .map(|(index, frame)| {
            let time = uint(0xe7, index as u32 * INTERVAL_MS);
            let block = element(0xa3, &[vec![0x81, 0, 0, 0x80], frame].concat());
            element(0x1f43b675, &[time, block].concat())
        })
        .collect();
    let mut segment = [info(), tracks()].concat();
    // CueClusterPosition always takes four bytes, so sizing the table
    // with an initial offset of zero is sufficient to locate the first cluster.
    let first = segment.len() + cues(0, &clusters).len();
    segment.extend(cues(first, &clusters));
    segment.extend(clusters.into_iter().flatten());
    [header(), element(0x18538067, &segment)].concat()
}
