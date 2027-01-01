// SPDX-License-Identifier: AGPL-3.0-or-later

//! 120 ms Matroska v4 marker movie. RFC 8794, RFC 9559 and the Matroska
//! V_AV1, A_OPUS and S_TEXT/WEBVTT mappings. One cue per keyframe and caption.

fn element(id: u32, payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let width = (1..=4)
        .find(|n| len < (1 << (7 * n)) - 1)
        .expect("small fixture");
    let vint = (len | (1 << (7 * width))).to_be_bytes();
    [
        &id.to_be_bytes()[id.leading_zeros() as usize / 8..],
        &vint[vint.len() - width..],
        payload,
    ]
    .concat()
}

fn uint(id: u32, value: u32) -> Vec<u8> {
    let start = (value.leading_zeros() as usize / 8).min(3);
    element(id, &value.to_be_bytes()[start..])
}

fn group(id: u32, fields: &[Vec<u8>]) -> Vec<u8> {
    element(id, &fields.concat())
}

fn header() -> Vec<u8> {
    group(
        0x1a45dfa3,
        &[
            uint(0x4286, 1),
            uint(0x42f7, 1),
            uint(0x42f2, 4),
            uint(0x42f3, 8),
            element(0x4282, b"matroska"),
            uint(0x4287, 4),
            uint(0x4285, 2),
        ],
    )
}

fn info() -> Vec<u8> {
    group(
        0x1549a966,
        &[
            uint(0x2ad7b1, 1_000_000),
            element(0x4489, &120f64.to_be_bytes()),
            element(0x4d80, b"GMS fixtures 1"),
            element(0x5741, b"GMS fixtures 1"),
        ],
    )
}

fn video() -> Vec<u8> {
    // AV1-ISOBMFF §2.3. Main, level index 31, 8-bit 4:2:0. Each sync
    // sample already carries the same sequence header as a sized OBU.
    let config = include_bytes!("../../../../contracts/media/av1/header.av1c");
    let color = group(
        0x55b0,
        &[
            uint(0x55b1, 1), // BT.709 matrix
            uint(0x55b2, 8),
            uint(0x55b7, 2), // centered horizontally (RFC 9559 table 13)
            uint(0x55b8, 2), // centered vertically (table 14)
            uint(0x55b9, 1), // limited range
            uint(0x55ba, 1), // BT.709 transfer
            uint(0x55bb, 1), // BT.709 primaries
        ],
    );
    group(
        0xae,
        &[
            uint(0xd7, 1),
            uint(0x73c5, 1),
            uint(0x83, 1),
            uint(0x9c, 0),
            uint(0x23e383, 40_000_000),
            element(0x22b59c, b"und"),
            element(0x86, b"V_AV1"),
            element(0x63a2, config),
            group(0xe0, &[uint(0xb0, 3840), uint(0xba, 2160), color]),
        ],
    )
}

fn audio(channels: u8) -> Vec<u8> {
    // RFC 7845 §5.1. The synthetic packets have no encoder priming to trim.
    let mut head = b"OpusHead".to_vec();
    head.extend([1, channels, 0, 0]); // version, output count, pre-skip
    head.extend(48_000u32.to_le_bytes());
    head.extend([0, 0, 0]); // gain, channel mapping family
    group(
        0xae,
        &[
            uint(0xd7, 2),
            uint(0x73c5, 2),
            uint(0x83, 2),
            uint(0x9c, 0),
            uint(0x23e383, 20_000_000),
            element(0x22b59c, b"und"),
            element(0x86, b"A_OPUS"),
            element(0x63a2, &head),
            uint(0x56aa, 0),          // CodecDelay matches OpusHead pre-skip
            uint(0x56bb, 80_000_000), // SeekPreRoll
            group(
                0xe1,
                &[
                    uint(0x9f, channels.into()),
                    element(0xb5, &48_000f64.to_be_bytes()),
                ],
            ),
        ],
    )
}

fn subtitle() -> Vec<u8> {
    group(
        0xae,
        &[
            uint(0xd7, 3),
            uint(0x73c5, 3),
            uint(0x83, 17),
            uint(0x9c, 0),
            uint(0x88, 0),
            uint(0x55aa, 1), // forced
            element(0x22b59c, b"eng"),
            element(0x86, b"S_TEXT/WEBVTT"),
            element(0x63a2, b"WEBVTT"),
        ],
    )
}

pub fn movie() -> Vec<u8> {
    panels(1)
}

pub fn stereo_movie() -> Vec<u8> {
    panels(2)
}

/// Wrap three independent rav1e Main 8-bit limited BT.709 4K keyframes.
fn panels(channels: u8) -> Vec<u8> {
    // RFC 6716 §3.1 and Table 56. One 20 ms fullband frame, followed
    // by the upper 1/32768 CELT range (15 one bits) and a zero tail bit.
    let toc = (31 << 3) | (u8::from(channels == 2) << 2);
    let [hi, lo] = (32_767u16 << 1).to_be_bytes();
    let silence = &[toc, hi, lo][..];
    let pictures: [&[u8]; 3] = [
        include_bytes!("../../../../contracts/media/av1/0.obu"),
        include_bytes!("../../../../contracts/media/av1/1.obu"),
        include_bytes!("../../../../contracts/media/av1/2.obu"),
    ];
    let tracks = group(0x1654ae6b, &[video(), audio(channels), subtitle()]);
    let mut segment = [info(), tracks].concat();
    let mut cues = Vec::new();
    for (time, picture) in [0, 40, 80].into_iter().zip(pictures) {
        let offset = u32::try_from(segment.len()).unwrap();
        let mut positions = vec![
            uint(0xb3, time),
            group(0xb7, &[uint(0xf7, 1), uint(0xf1, offset)]),
        ];
        let mut cluster = uint(0xe7, time);
        cluster.extend(element(0xa3, &[&[0x81, 0, 0, 0x80], picture].concat()));
        cluster.extend(element(0xa3, &[&[0x82, 0, 0, 0x80], silence].concat()));
        if time == 40 {
            let relative = u32::try_from(cluster.len()).unwrap();
            positions.push(group(
                0xb7,
                &[
                    uint(0xf7, 3),
                    uint(0xf1, offset),
                    uint(0xf0, relative),
                    uint(0xb2, 40),
                ],
            ));
            cluster.extend(group(
                0xa0,
                &[element(0xa1, b"\x83\x00\x00\x00Marker"), uint(0x9b, 40)],
            ));
        }
        cluster.extend(element(0xa3, &[&[0x82, 0, 20, 0x80], silence].concat()));
        segment.extend(element(0x1f43b675, &cluster));
        cues.push(group(0xbb, &positions));
    }
    segment.extend(group(0x1c53bb6b, &cues));
    [header(), element(0x18538067, &segment)].concat()
}
