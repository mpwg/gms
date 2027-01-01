// SPDX-License-Identifier: AGPL-3.0-or-later

//! ISO/IEC 14496-12:2026. One video track with a single contiguous chunk.

use super::{FRAMES, HEIGHT, INTERVAL_MS, WIDTH, h264};

fn atom(tag: &[u8; 4], bytes: &[u8]) -> Vec<u8> {
    let len = (8 + bytes.len()) as u32;
    [&len.to_be_bytes()[..], tag, bytes].concat()
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|x| x.to_be_bytes()).collect()
}

const IDENTITY: [u32; 9] = [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30];
const DURATION: u32 = FRAMES * INTERVAL_MS;

fn video_description() -> Vec<u8> {
    let mut entry = vec![0; 78];
    entry[7] = 1; // local data reference
    entry[24..28].copy_from_slice(&((WIDTH << 16) | HEIGHT).to_be_bytes());
    entry[28..36].copy_from_slice(&words(&[72 << 16, 72 << 16]));
    entry[41] = 1; // one picture per sample
    entry[74..78].copy_from_slice(&[0, 24, 0xff, 0xff]);
    entry.extend(atom(b"avcC", &h264::configuration()));
    let avc = atom(b"avc1", &entry);
    atom(b"stsd", &[words(&[0, 1]), avc].concat())
}

fn movie(offset: u32, sizes: &[u32]) -> Vec<u8> {
    let mut header = words(&[0, 0, 0, 1000, DURATION, 1 << 16, 1 << 24, 0, 0]);
    header.extend(words(&IDENTITY));
    header.extend(words(&[0, 0, 0, 0, 0, 0, 2]));
    let mut track = words(&[3, 0, 0, 1, 0, DURATION, 0, 0, 0, 0]);
    track.extend(words(&IDENTITY));
    track.extend(words(&[WIDTH << 16, HEIGHT << 16]));
    let times = atom(b"mdhd", &words(&[0, 0, 0, 1000, DURATION, 0x55c4_0000]));
    let mut handler = words(&[0, 0]);
    handler.extend(b"vide");
    handler.extend([0; 12]);
    handler.extend(b"Video\0");
    let reference = atom(
        b"dref",
        &[words(&[0, 1]), atom(b"url ", &words(&[1]))].concat(),
    );
    let keys: Vec<u8> = (1..=FRAMES).flat_map(u32::to_be_bytes).collect();
    let table = [
        video_description(),
        atom(b"stts", &words(&[0, 1, FRAMES, INTERVAL_MS])),
        atom(b"stss", &[words(&[0, FRAMES]), keys].concat()),
        atom(b"stsc", &words(&[0, 1, 1, FRAMES, 1])),
        atom(b"stsz", &[words(&[0, 0, FRAMES]), words(sizes)].concat()),
        atom(b"stco", &words(&[0, 1, offset])),
    ]
    .concat();
    let info = [
        atom(b"vmhd", &words(&[1, 0, 0])),
        atom(b"dinf", &reference),
        atom(b"stbl", &table),
    ]
    .concat();
    let media = [times, atom(b"hdlr", &handler), atom(b"minf", &info)].concat();
    let video = [atom(b"tkhd", &track), atom(b"mdia", &media)].concat();
    atom(
        b"moov",
        &[atom(b"mvhd", &header), atom(b"trak", &video)].concat(),
    )
}

pub(super) fn wrap(frames: impl Iterator<Item = Vec<u8>>) -> Vec<u8> {
    let mut data = Vec::new();
    let mut sizes = Vec::new();
    for frame in frames {
        sizes.push(frame.len() as u32);
        data.extend(frame);
    }
    let mut file = atom(b"ftyp", b"isom\0\0\x02\0isomiso2avc1mp41");
    // All offsets use fixed-width fields. Size moov before setting stco
    // so that a streaming reader can inspect it before the media bytes.
    let offset = file.len() + movie(0, &sizes).len() + 8;
    file.extend(movie(offset as u32, &sizes));
    file.extend(atom(b"mdat", &data));
    file
}
