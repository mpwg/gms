// SPDX-License-Identifier: AGPL-3.0-or-later

//! Eight seconds of synthetic video and two offset mono AAC tracks for #63.
//! RFC 8794, RFC 9559 and <https://www.matroska.org/technical/codec_specs.html>.

use std::{fs::File, io::Write};

#[path = "fixtures/h264.rs"]
mod h264;

const WIDTH: u32 = 32;
const HEIGHT: u32 = 32;
const INTERVAL_MS: u32 = 1000;
const FRAMES: u32 = 8;
const DURATION_MS: u32 = FRAMES * INTERVAL_MS;
const RATE: u32 = 32_000;
const AUDIO_MS: u32 = 1024 * 1000 / RATE;

fn element(id: u32, data: &[u8]) -> Vec<u8> {
    let mut bytes = id.to_be_bytes()[id.leading_zeros() as usize / 8..].to_vec();
    // Reserve the all-ones EBML size for unknown lengths.
    let width = (1..=4)
        .find(|n| data.len() < (1 << (7 * n)) - 1)
        .expect("small fixture");
    let size = (data.len() | (1 << (7 * width))).to_be_bytes();
    bytes.extend_from_slice(&size[size.len() - width..]);
    bytes.extend_from_slice(data);
    bytes
}

fn uint(id: u32, n: u32) -> Vec<u8> {
    element(
        id,
        &n.to_be_bytes()[(n.leading_zeros() as usize / 8).min(3)..],
    )
}

fn track(number: u32) -> Vec<u8> {
    let mut entry = [
        uint(0xd7, number),
        uint(0x73c5, number),
        uint(0x88, u32::from(number != 3)),
        uint(0x9c, 0), // no lacing
        element(0x22b59c, b"und"),
    ]
    .concat();
    if number == 1 {
        entry.extend(uint(0x83, 1));
        entry.extend(uint(0x23e383, INTERVAL_MS * 1_000_000));
        entry.extend(element(0x86, b"V_MPEG4/ISO/AVC"));
        entry.extend(element(0x63a2, &h264::configuration()));
        entry.extend(element(
            0xe0,
            &[uint(0xb0, WIDTH), uint(0xba, HEIGHT)].concat(),
        ));
    } else {
        entry.extend(uint(0x83, 2));
        entry.extend(uint(0x23e383, AUDIO_MS * 1_000_000));
        entry.extend(element(0x86, b"A_AAC"));
        // ISO/IEC 14496-3:2019 subpart 1. AAC LC, rate index 5, mono, 1024 samples.
        let config = (2_u16 << 11) | (5 << 7) | (1 << 3);
        entry.extend(element(0x63a2, &config.to_be_bytes()));
        let audio = [element(0xb5, &f64::from(RATE).to_be_bytes()), uint(0x9f, 1)].concat();
        entry.extend(element(0xe1, &audio));
    }
    element(0xae, &entry)
}

// ISO/IEC 14496-3:2019 subpart 4, individual_channel_stream and pulse_data.
// One spectral pulse on a silent long window. At 32 kHz the first four
// scalefactor bands span 16 coefficients. Each HCB 1 zero tuple costs one bit.
fn pulse(line: u8) -> Vec<u8> {
    let fields = [
        (0_u128, 7), // single_channel_element, instance 0
        (164, 8),    // global_gain
        (0, 4),
        (4, 6),
        (0, 1), // long sine window, max_sfb 4, no prediction
        (1, 4),
        (4, 5), // one HCB 1 section of length 4
        (0, 4), // four zero scale factor differences
        (1, 1),
        (0, 2),
        (0, 6), // one pulse starting at band 0
        (u128::from(line), 5),
        (8, 4), // pulse_offset and pulse_amp
        (0, 2),
        (0, 4), // no TNS or gain control, four zero tuples
        (7, 3),
        (0, 6), // ID_END and byte alignment
    ];
    let bits = fields
        .into_iter()
        .fold(0_u128, |bits, (value, width)| (bits << width) | value);
    bits.to_be_bytes()[7..].to_vec()
}

fn clusters() -> Vec<u8> {
    let mut samples: Vec<_> = h264::frames(84, 169, 100)
        .zip(0..FRAMES)
        .map(|(video, n)| (n * INTERVAL_MS, 1_u8, video))
        .collect();
    for (track, start, line, gain) in [(2, 0, 7, 100_u32), (3, 1000, 15, 101)] {
        samples.push((start, track, pulse(line)));
        // SCE with max_sfb zero and ID_END. Distinct gains identify even
        // silent samples. Only complete 32 ms access units fit in the file.
        let silence = ((gain << 17) | 7).to_be_bytes();
        for n in 1..(DURATION_MS - start) / AUDIO_MS {
            samples.push((start + n * AUDIO_MS, track, silence.to_vec()));
        }
    }
    samples.sort_unstable_by_key(|(ms, track, _)| (*ms, *track));
    let mut bytes = Vec::new();
    for group in samples.chunk_by(|a, b| a.0 / INTERVAL_MS == b.0 / INTERVAL_MS) {
        let base = group[0].0;
        let mut cluster = uint(0xe7, base);
        for (ms, track, data) in group {
            let mut block = vec![0x80 | track];
            block.extend(((ms - base) as i16).to_be_bytes());
            block.push(0x80); // keyframe
            block.extend_from_slice(data);
            cluster.extend(element(0xa3, &block));
        }
        bytes.extend(element(0x1f43b675, &cluster));
    }
    bytes
}

fn fixture() -> Vec<u8> {
    let header = [
        uint(0x4286, 1),
        uint(0x42f7, 1),
        uint(0x42f2, 4),
        uint(0x42f3, 8),
        element(0x4282, b"matroska"),
        uint(0x4287, 4),
        uint(0x4285, 2),
    ]
    .concat();
    let info = [
        uint(0x2ad7b1, 1_000_000),
        element(0x4489, &f64::from(DURATION_MS).to_be_bytes()),
        element(0x4d80, b"GMS remux fixture"),
        element(0x5741, b"GMS remux fixture"),
    ]
    .concat();
    let tracks = [track(1), track(2), track(3)].concat();
    let segment = [
        element(0x1549a966, &info),
        element(0x1654ae6b, &tracks),
        clusters(),
    ]
    .concat();
    [element(0x1a45dfa3, &header), element(0x18538067, &segment)].concat()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let (Some(path), None) = (args.next(), args.next()) else {
        return Err("usage: remux_fixture OUTPUT.mkv".into());
    };
    File::create_new(path)?.write_all(&fixture())?;
    Ok(())
}
