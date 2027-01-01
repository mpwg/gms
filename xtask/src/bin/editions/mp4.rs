// SPDX-License-Identifier: AGPL-3.0-or-later

//! ISO/IEC 14496-12:2026, 14496-14 and 14496-15:2024. Each four-second
//! chunk of AVC pictures is followed by exactly 125 AAC access units.

use super::{Clip, SCENE_SECONDS};

const IDENTITY: [u32; 9] = [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30];
const SCALE: u32 = 1_000;
const CHUNK_SECONDS: u32 = 4;
const AUDIO_RATE: u32 = 32_000;
const AUDIO_DELTA: u32 = 1024;
const AUDIO_PER_CHUNK: u32 = CHUNK_SECONDS * AUDIO_RATE / AUDIO_DELTA;
const _: () = assert!((CHUNK_SECONDS * AUDIO_RATE).is_multiple_of(AUDIO_DELTA));

// ISO/IEC 14496-3:2019 subpart 4. A single-channel element with global
// gain 100, a long window, no coded bands or tools, followed by ID_END.
const SILENCE: [u8; 4] = (100_u32 << 17 | 0b111).to_be_bytes();

fn words(fields: &[u32]) -> Vec<u8> {
    fields.iter().flat_map(|x| x.to_be_bytes()).collect()
}

fn atom(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let length = (8 + data.len()) as u32;
    [&length.to_be_bytes()[..], tag, data].concat()
}

fn avc(clip: Clip, config: &[u8]) -> Vec<u8> {
    let (width, height) = clip.dimensions();
    let mut entry = vec![0; 78];
    entry[7] = 1; // local data reference
    entry[24..28].copy_from_slice(&((width << 16) | height).to_be_bytes());
    entry[28..36].copy_from_slice(&words(&[72 << 16, 72 << 16]));
    entry[41] = 1; // one picture per sample
    entry[74..78].copy_from_slice(&[0, 24, 0xff, 0xff]);
    entry.extend(atom(b"avcC", config));
    atom(b"avc1", &entry)
}

fn aac() -> Vec<u8> {
    // AudioSpecificConfig: AAC LC, rate index 5 (32 kHz), one channel,
    // 1024 samples per access unit. Four bytes every 32 ms = 1000 bit/s.
    let config = (2_u16 << 11) | (5 << 7) | (1 << 3);
    let mut esds = vec![
        0, 0, 0, 0, // FullBox
        3, 25, 0, 2, 0, // ES_Descriptor for track 2
        4, 17, 0x40, 0x15, // DecoderConfigDescriptor for MPEG-4 audio
        0, 3, 0, // decoder buffer size
    ];
    esds.extend(words(&[1000, 1000]));
    esds.extend([5, 2]);
    esds.extend(config.to_be_bytes());
    esds.extend([6, 1, 2]); // SLConfigDescriptor
    let mut entry = words(&[0, 1, 0, 0, 1 << 16 | 16, 0, AUDIO_RATE << 16]);
    entry.extend(atom(b"esds", &esds));
    atom(b"mp4a", &entry)
}

enum Track<'a> {
    Video { config: &'a [u8], sizes: &'a [u32] },
    Audio,
}

impl Track<'_> {
    fn table(&self, clip: Clip, offsets: &[u32], base: u32) -> Vec<u8> {
        let (entry, per_chunk, delta) = match self {
            Self::Video { config, .. } => (avc(clip, config), CHUNK_SECONDS, SCALE),
            Self::Audio => (aac(), AUDIO_PER_CHUNK, AUDIO_DELTA),
        };
        let count = offsets.len() as u32 * per_chunk;
        let mut table = atom(b"stsd", &[words(&[0, 1]), entry].concat());
        table.extend(atom(b"stts", &words(&[0, 1, count, delta])));
        table.extend(atom(b"stsc", &words(&[0, 1, 1, per_chunk, 1])));
        match self {
            Self::Video { sizes, .. } => {
                let keys: Vec<_> = (1..=count).step_by(SCENE_SECONDS as usize).collect();
                table.extend(atom(
                    b"stss",
                    &[words(&[0, keys.len() as u32]), words(&keys)].concat(),
                ));
                table.extend(atom(
                    b"stsz",
                    &[words(&[0, 0, count]), words(sizes)].concat(),
                ));
            }
            Self::Audio => table.extend(atom(b"stsz", &words(&[0, SILENCE.len() as u32, count]))),
        }
        let mut stco = words(&[0, offsets.len() as u32]);
        for offset in offsets {
            stco.extend((base + offset).to_be_bytes());
        }
        table.extend(atom(b"stco", &stco));
        atom(b"stbl", &table)
    }

    fn header(&self, clip: Clip) -> Vec<u8> {
        let (id, volume, (width, height)) = match self {
            Self::Video { .. } => (1, 0, clip.dimensions()),
            Self::Audio => (2, 1 << 24, (0, 0)),
        };
        let mut track = words(&[3, 0, 0, id, 0, clip.seconds() * SCALE, 0, 0, 0, volume]);
        track.extend(words(&IDENTITY));
        track.extend(words(&[width << 16, height << 16]));
        atom(b"tkhd", &track)
    }

    fn encode(&self, clip: Clip, offsets: &[u32], base: u32) -> Vec<u8> {
        let (kind, rate, header) = match self {
            Self::Video { .. } => (b"vide", SCALE, atom(b"vmhd", &words(&[1, 0, 0]))),
            Self::Audio => (b"soun", AUDIO_RATE, atom(b"smhd", &words(&[0, 0]))),
        };
        let times = words(&[0, 0, 0, rate, clip.seconds() * rate, 0x55c4_0000]);
        let mut handler = words(&[0, 0]);
        handler.extend(kind);
        handler.extend([0; 13]);
        let reference = atom(
            b"dref",
            &[words(&[0, 1]), atom(b"url ", &words(&[1]))].concat(),
        );
        let info = [
            header,
            atom(b"dinf", &reference),
            self.table(clip, offsets, base),
        ]
        .concat();
        let media = [
            atom(b"mdhd", &times),
            atom(b"hdlr", &handler),
            atom(b"minf", &info),
        ]
        .concat();
        atom(
            b"trak",
            &[self.header(clip), atom(b"mdia", &media)].concat(),
        )
    }
}

pub(super) fn wrap(clip: Clip, config: &[u8], picture: impl Fn(u32) -> Vec<u8>) -> Vec<u8> {
    assert!(clip.seconds().is_multiple_of(CHUNK_SECONDS));
    let silence = SILENCE.repeat(AUDIO_PER_CHUNK as usize);
    let mut data = Vec::new();
    let mut sizes = Vec::new();
    let mut video = Vec::new();
    let mut audio = Vec::new();
    for start in (0..clip.seconds()).step_by(CHUNK_SECONDS as usize) {
        video.push(data.len() as u32);
        for second in start..start + CHUNK_SECONDS {
            let sample = picture(second);
            sizes.push(sample.len() as u32);
            data.extend(sample);
        }
        audio.push(data.len() as u32);
        data.extend_from_slice(&silence);
    }
    let duration = clip.seconds() * SCALE;
    let mut movie = words(&[0, 0, 0, SCALE, duration, 1 << 16, 1 << 24, 0, 0]);
    movie.extend(words(&IDENTITY));
    movie.extend(words(&[0, 0, 0, 0, 0, 0, 3]));
    let metadata = |base| {
        let pictures = Track::Video {
            config,
            sizes: &sizes,
        }
        .encode(clip, &video, base);
        let sound = Track::Audio.encode(clip, &audio, base);
        atom(b"moov", &[atom(b"mvhd", &movie), pictures, sound].concat())
    };
    let mut bytes = atom(b"ftyp", b"isom\0\0\x02\0isomiso2avc1mp41");
    // The width of stco is fixed, so the first pass determines where mdat starts.
    let offset = (bytes.len() + metadata(0).len() + 8) as u32;
    bytes.extend(metadata(offset));
    bytes.extend(atom(b"mdat", &data));
    bytes
}
