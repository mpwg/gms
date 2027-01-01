// SPDX-License-Identifier: AGPL-3.0-or-later

//! Matroska v4 episode for #6 T2. RFC 8794, RFC 9559 and the Matroska codec
//! mappings for V_MPEG4/ISO/AVC and A_AAC. Every cluster starts with an IDR.

#[path = "../fixtures/h264.rs"]
mod h264;

pub const SECONDS: u32 = 32 * 60;
pub const STOP: u32 = SECONDS / 2;
pub const WIDTH: u32 = 32;
pub const HEIGHT: u32 = 32;
pub const GOP: u32 = 4;
pub const AUDIO_RATE: u32 = 32_000;
const AUDIO_MS: u32 = 1024 * 1000 / AUDIO_RATE;
const INTERVAL_MS: u32 = 1000;
const FRAMES: u32 = 2; // Two alternating IDR IDs for each swatch.

fn start(out: &mut Vec<u8>, id: u32, length: usize) {
    out.extend_from_slice(&id.to_be_bytes()[id.leading_zeros() as usize / 8..]);
    // The all-ones value is reserved for elements of unknown length.
    let width = (1..=4)
        .find(|n| length < (1 << (7 * n)) - 1)
        .expect("small episode");
    let size = (length | (1 << (7 * width))).to_be_bytes();
    out.extend_from_slice(&size[size.len() - width..]);
}

fn element(id: u32, data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(data.len() + 8);
    start(&mut bytes, id, data.len());
    bytes.extend_from_slice(data);
    bytes
}

fn uint(id: u32, n: u32) -> Vec<u8> {
    let first = (n.leading_zeros() as usize / 8).min(3);
    element(id, &n.to_be_bytes()[first..])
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
    let duration = f64::from(SECONDS * 1000);
    element(
        0x1549a966,
        &[
            uint(0x2ad7b1, 1_000_000),
            element(0x4489, &duration.to_be_bytes()),
            element(0x4d80, b"GMS long episode 1"),
            element(0x5741, b"GMS long episode 1"),
        ]
        .concat(),
    )
}

fn tracks() -> Vec<u8> {
    let picture = element(0xe0, &[uint(0xb0, WIDTH), uint(0xba, HEIGHT)].concat());
    let video = element(
        0xae,
        &[
            uint(0xd7, 1),
            uint(0x73c5, 1),
            uint(0x83, 1),
            uint(0x9c, 0), // one frame per block
            uint(0x23e383, INTERVAL_MS * 1_000_000),
            element(0x22b59c, b"und"),
            element(0x86, b"V_MPEG4/ISO/AVC"),
            element(0x63a2, &h264::configuration()),
            picture,
        ]
        .concat(),
    );
    // ISO/IEC 14496-3:2019 AudioSpecificConfig: AAC LC, sampling index 5
    // (32 kHz), one channel, 1024 samples per access unit, no extensions.
    let config = (2_u16 << 11) | (5 << 7) | (1 << 3);
    let sound = element(
        0xe1,
        &[
            element(0xb5, &f64::from(AUDIO_RATE).to_be_bytes()),
            uint(0x9f, 1),
        ]
        .concat(),
    );
    let audio = element(
        0xae,
        &[
            uint(0xd7, 2),
            uint(0x73c5, 2),
            uint(0x83, 2),
            uint(0x9c, 0),
            uint(0x23e383, AUDIO_MS * 1_000_000),
            element(0x22b59c, b"und"),
            element(0x86, b"A_AAC"),
            element(0x63a2, &config.to_be_bytes()),
            sound,
        ]
        .concat(),
    );
    element(0x1654ae6b, &[video, audio].concat())
}

fn keyframe(second: u32) -> Vec<u8> {
    let minute = second / 60;
    // Cool blue squares brighten through each minute. A single magenta
    // interval marks the exact point to stop before handing off to Infuse.
    let (y, cb, cr) = if second == STOP {
        (118, 179, 187)
    } else {
        (
            95 + 3 * ((second % 60) / GOP) as u8,
            145 + 7 * ((minute * 5) % 8) as u8,
            67 + 8 * (minute / 8) as u8,
        )
    };
    h264::frames(y, cb, cr)
        .nth((second / GOP % 2) as usize)
        .expect("two IDR variants")
}

// ITU-T H.264 (08/2024), §§7.3.3, 7.3.4 and 8.4. The P slice predicts
// all four macroblocks from the last picture without a residual signal.
fn hold(frame_num: u8) -> [u8; 8] {
    [
        0,
        0,
        0,
        4,
        0x41,                         // four-byte NAL, reference picture
        0b1110_0000 | frame_num << 1, // MB 0, P, PPS 0, frame number
        0b0010_1000,                  // default references, QP delta 0, no deblocking
        0b1011_0000,                  // mb_skip_run = ue(4) spans the final two bytes, then stop
    ]
}

fn block(cluster: &mut Vec<u8>, track: u8, ms: u32, key: bool, sample: &[u8]) {
    start(cluster, 0xa3, 4 + sample.len());
    cluster.push(0x80 | track);
    cluster.extend((ms as i16).to_be_bytes());
    cluster.push(if key { 0x80 } else { 0 });
    cluster.extend_from_slice(sample);
}

fn cluster(second: u32) -> Vec<u8> {
    let mut bytes = uint(0xe7, second * 1000);
    // ISO/IEC 14496-3:2019 subpart 4. A single channel with global_gain 100,
    // a long window, no spectral bands, no optional tools, then ID_END.
    let silence = (100_u32 << 17 | 0b111).to_be_bytes();
    let mut audio_ms = 0;
    for frame in 0..GOP {
        let ms = frame * INTERVAL_MS;
        if frame == 0 {
            block(&mut bytes, 1, ms, true, &keyframe(second));
        } else {
            block(&mut bytes, 1, ms, false, &hold(frame as u8));
        }
        // Exactly 125 audio access units fit the four-second cluster.
        while audio_ms < ms + INTERVAL_MS {
            block(&mut bytes, 2, audio_ms, true, &silence);
            audio_ms += AUDIO_MS;
        }
    }
    element(0x1f43b675, &bytes)
}

// RFC 9559 §§6.4 and 22. Cue points refer to the first block in each
// cluster. Positions are relative to the beginning of Segment data.
fn cues(mut offset: usize, clusters: &[Vec<u8>]) -> Vec<u8> {
    let mut points = Vec::new();
    for (i, cluster) in clusters.iter().enumerate() {
        let time = uint(0xb3, i as u32 * GOP * 1000);
        let location = element(0xf1, &(offset as u32).to_be_bytes());
        let positions = element(0xb7, &[uint(0xf7, 1), location].concat());
        points.extend(element(0xbb, &[time, positions].concat()));
        offset += cluster.len();
    }
    element(0x1c53bb6b, &points)
}

pub fn build() -> Vec<u8> {
    let clusters: Vec<_> = (0..SECONDS).step_by(GOP as usize).map(cluster).collect();
    let mut segment = [info(), tracks()].concat();
    // Fixed-width CueClusterPosition fields make the table size independent
    // of its final location. Put it ahead of the clusters for remote reads.
    let base = segment.len() + cues(0, &clusters).len();
    segment.extend(cues(base, &clusters));
    for cluster in clusters {
        segment.extend(cluster);
    }
    [header(), element(0x18538067, &segment)].concat()
}
