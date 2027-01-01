// SPDX-License-Identifier: AGPL-3.0-or-later

//! ISO/IEC 14496-12:2026, 14496-14 and 14496-15:2024. The movie metadata
//! precedes the samples. Both tracks use the same four-second chunk period
//! so their offsets advance together without rounding the audio timeline.

use super::{
    AUDIO_RATE, HEIGHT, INTERVAL_MS, KEY_INTERVAL, SECONDS, WIDTH, h264, hold, keyframe, silence,
};

const CHUNK_SECONDS: u32 = 4;
const AUDIO_DELTA: u32 = 1024;
const AUDIO_PER_CHUNK: u32 = AUDIO_RATE * CHUNK_SECONDS / AUDIO_DELTA;
const SCALE: u32 = 1000;
const DURATION: u32 = SECONDS * SCALE;
const IDENTITY: [u32; 9] = [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30];

fn atom(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let size = (data.len() + 8) as u32;
    [&size.to_be_bytes()[..], tag, data].concat()
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn avc() -> Vec<u8> {
    let mut entry = vec![0; 78];
    entry[7] = 1;
    entry[24..28].copy_from_slice(&((WIDTH << 16) | HEIGHT).to_be_bytes());
    entry[28..36].copy_from_slice(&words(&[72 << 16, 72 << 16]));
    entry[41] = 1;
    entry[74..78].copy_from_slice(&[0, 24, 0xff, 0xff]);
    entry.extend(atom(b"avcC", &h264::configuration()));
    atom(b"avc1", &entry)
}

fn aac() -> Vec<u8> {
    // ISO/IEC 14496-3:2019 subparts 1 and 4. AudioSpecificConfig has
    // object type 2 (LC), frequency index 5 (32 kHz), one channel, 1024
    // samples per access unit and no optional tools.
    let config = (2_u16 << 11) | (5 << 7) | (1 << 3);
    let mut esds = vec![
        0, 0, 0, 0, // FullBox
        3, 25, 0, 2, 0, // ES_Descriptor, ES_ID 2
        4, 17, 0x40, 0x15, // DecoderConfigDescriptor, MPEG-4 audio
        0, 3, 0, // 768-byte decoder buffer
    ];
    // Each 32 ms access unit occupies four bytes (1000 bits/second).
    esds.extend(words(&[1000, 1000]));
    esds.extend([5, 2]);
    esds.extend(config.to_be_bytes());
    esds.extend([6, 1, 2]); // SLConfigDescriptor for MP4
    let mut entry = words(&[0, 1, 0, 0, 1 << 16 | 16, 0, AUDIO_RATE << 16]);
    entry.extend(atom(b"esds", &esds));
    atom(b"mp4a", &entry)
}

#[derive(Default)]
struct Samples {
    bytes: Vec<u8>,
    video_offsets: Vec<u32>,
    audio_offsets: Vec<u32>,
    video_sizes: Vec<u32>,
}

fn samples() -> Samples {
    let holds: Vec<_> = (1..KEY_INTERVAL).map(|n| hold(n as u8)).collect();
    let audio = silence().repeat(AUDIO_PER_CHUNK as usize);
    let mut data = Samples::default();
    for second in 0..SECONDS {
        if second % CHUNK_SECONDS == 0 {
            data.video_offsets.push(data.bytes.len() as u32);
        }
        let start = data.bytes.len();
        match second % KEY_INTERVAL {
            0 => data.bytes.extend(keyframe(second)),
            n => data.bytes.extend(holds[n as usize - 1]),
        }
        data.video_sizes.push((data.bytes.len() - start) as u32);
        if (second + 1) % CHUNK_SECONDS == 0 {
            data.audio_offsets.push(data.bytes.len() as u32);
            data.bytes.extend_from_slice(&audio);
        }
    }
    data
}

enum Track<'a> {
    Video(&'a [u32]),
    Audio,
}

impl Track<'_> {
    fn header(&self) -> Vec<u8> {
        let (id, volume, width, height) = match self {
            Self::Video(_) => (1, 0, WIDTH, HEIGHT),
            Self::Audio => (2, 1 << 24, 0, 0),
        };
        let mut tkhd = words(&[3, 0, 0, id, 0, DURATION, 0, 0, 0, volume]);
        tkhd.extend(words(&IDENTITY));
        tkhd.extend(words(&[width << 16, height << 16]));
        atom(b"tkhd", &tkhd)
    }

    fn table(&self, offsets: &[u32], base: u32) -> Vec<u8> {
        let (description, delta, per_chunk) = match self {
            Self::Video(_) => (avc(), INTERVAL_MS, CHUNK_SECONDS),
            Self::Audio => (aac(), AUDIO_DELTA, AUDIO_PER_CHUNK),
        };
        let count = offsets.len() as u32 * per_chunk;
        let mut table = atom(b"stsd", &[words(&[0, 1]), description].concat());
        table.extend(atom(b"stts", &words(&[0, 1, count, delta])));
        table.extend(atom(b"stsc", &words(&[0, 1, 1, per_chunk, 1])));
        match self {
            Self::Video(sizes) => {
                let keys: Vec<_> = (1..=count).step_by(KEY_INTERVAL as usize).collect();
                table.extend(atom(
                    b"stss",
                    &[words(&[0, keys.len() as u32]), words(&keys)].concat(),
                ));
                table.extend(atom(
                    b"stsz",
                    &[words(&[0, 0, count]), words(sizes)].concat(),
                ));
            }
            Self::Audio => table.extend(atom(b"stsz", &words(&[0, 4, count]))),
        }
        let mut stco = words(&[0, offsets.len() as u32]);
        for offset in offsets {
            stco.extend((base + offset).to_be_bytes());
        }
        table.extend(atom(b"stco", &stco));
        atom(b"stbl", &table)
    }

    fn encode(&self, offsets: &[u32], base: u32) -> Vec<u8> {
        let (handler, rate, media) = match self {
            Self::Video(_) => (b"vide", SCALE, atom(b"vmhd", &words(&[1, 0, 0]))),
            Self::Audio => (b"soun", AUDIO_RATE, atom(b"smhd", &words(&[0, 0]))),
        };
        let mdhd = words(&[0, 0, 0, rate, SECONDS * rate, 0x55c4_0000]);
        let mut hdlr = words(&[0, 0]);
        hdlr.extend(handler);
        hdlr.extend([0; 13]);
        let dref = atom(
            b"dref",
            &[words(&[0, 1]), atom(b"url ", &words(&[1]))].concat(),
        );
        let minf = [media, atom(b"dinf", &dref), self.table(offsets, base)].concat();
        let mdia = [
            atom(b"mdhd", &mdhd),
            atom(b"hdlr", &hdlr),
            atom(b"minf", &minf),
        ]
        .concat();
        atom(b"trak", &[self.header(), atom(b"mdia", &mdia)].concat())
    }
}

fn metadata(data: &Samples, base: u32) -> Vec<u8> {
    let mut mvhd = words(&[0, 0, 0, SCALE, DURATION, 1 << 16, 1 << 24, 0, 0]);
    mvhd.extend(words(&IDENTITY));
    mvhd.extend(words(&[0, 0, 0, 0, 0, 0, 3]));
    let video = Track::Video(&data.video_sizes).encode(&data.video_offsets, base);
    let audio = Track::Audio.encode(&data.audio_offsets, base);
    atom(b"moov", &[atom(b"mvhd", &mvhd), video, audio].concat())
}

pub(super) fn build() -> Vec<u8> {
    let data = samples();
    let mut file = atom(b"ftyp", b"isom\0\0\x02\0isomiso2avc1mp41");
    // All chunk offsets have fixed width, so the first pass determines
    // the absolute start of the media data for the final offset tables.
    let base = (file.len() + metadata(&data, 0).len() + 8) as u32;
    file.extend(metadata(&data, base));
    file.extend(atom(b"mdat", &data.bytes));
    file
}
