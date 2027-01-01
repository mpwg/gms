// SPDX-License-Identifier: AGPL-3.0-or-later

//! #8 T2. Synthetic editions, ISO/IEC 14496-12:2026 and 14496-15:2024
//! sample tables and AVC framing, ITU-T H.264 (08/2024) §§7–9 and Annex A,
//! ISO/IEC 14496-3:2019 subparts 1 and 4 for AAC LC. Radarr 7.1.2.11103
//! rejects the video-only editions at manual import.

use std::{
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::Duration,
};

use gms_media::{Kind, mp4};

const HD: &str = "same-1080p.mp4";
const UHD: &str = "same-2160p.mp4";
const SHORT: &str = "other-2160p.mp4";

fn run(args: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_editions"))
        .args(args)
        .output()
        .unwrap()
}

struct Workspace(PathBuf);

impl Workspace {
    fn new(name: &str) -> Self {
        let parent =
            std::env::temp_dir().join(format!("gms-editions-{}-{name}", std::process::id()));
        fs::create_dir(&parent).unwrap();
        Self(parent)
    }

    fn generate(&self, name: &str) -> PathBuf {
        let dir = self.0.join(name);
        let result = run(&[&dir]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(dir.is_dir(), "missing output directory");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        dir
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn two_resolutions_share_sync_points_and_the_other_cut_ends_earlier() {
    let temp = Workspace::new("tracks");
    let dir = temp.generate("films");
    for (name, width, height, seconds) in [
        (HD, 1920, 1080, 720),
        (UHD, 3840, 2160, 720),
        (SHORT, 3840, 2160, 480),
    ] {
        let bytes = fs::read(dir.join(name)).unwrap();
        let movie = mp4::inspect(&mut Cursor::new(&bytes), 64 * 1024).unwrap();
        let duration = Some(Duration::from_secs(seconds));
        assert_eq!(movie.duration, duration);
        assert_eq!(movie.tracks.len(), 2, "{name}");
        let sound = &movie.tracks[1];
        assert_eq!(sound.kind, Kind::Audio);
        assert_eq!(sound.codec.as_deref(), Some("mp4a"));
        assert_eq!(sound.profile.as_deref(), Some("AAC LC"));
        assert_eq!(sound.duration, duration);
        let audio = sound.audio.as_ref().unwrap();
        assert_eq!(audio.channels, Some(1));
        assert_eq!(audio.sample_rate, Some(32_000));
        let track = &movie.tracks[0];
        assert_eq!(track.kind, Kind::Video);
        assert_eq!(track.codec.as_deref(), Some("avc1"));
        assert_eq!(track.duration, duration);
        let video = track.video.as_ref().unwrap();
        assert_eq!((video.width, video.height), (Some(width), Some(height)));
        let (pictures, silence): (Vec<_>, Vec<_>) = movie
            .seek_points
            .iter()
            .partition(|p| p.track == track.number);
        assert_eq!(pictures.len(), seconds as usize / 10);
        for (index, point) in pictures.iter().enumerate() {
            assert_eq!(point.time, Duration::from_secs(10 * index as u64));
            assert_eq!(bytes[point.offset as usize + 4] & 31, 5);
        }
        assert_eq!(silence.len(), seconds as usize / 4);
        for (index, point) in silence.iter().enumerate() {
            assert_eq!(point.track, sound.number);
            assert_eq!(point.time, Duration::from_secs(4 * index as u64));
            assert_eq!(word(&bytes, point.offset as usize), 0x00c8_0007);
        }
    }
}

#[test]
fn only_one_new_directory_is_allowed() {
    let temp = Workspace::new("cli");
    let original = temp.0.join(HD);
    fs::write(&original, b"preserve").unwrap();
    assert!(!run(&[&temp.0]).status.success());
    assert_eq!(fs::read(&original).unwrap(), b"preserve");
    assert!(!run(&[]).status.success());
    let unused = temp.0.join("unused");
    assert!(!run(&[&unused, &unused]).status.success());
    assert!(!unused.exists());
}

fn word(data: &[u8], offset: usize) -> usize {
    u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap()) as usize
}

fn boxes<'a>(mut data: &'a [u8], tag: &[u8; 4]) -> Vec<&'a [u8]> {
    let mut found = Vec::new();
    while !data.is_empty() {
        let length = word(data, 0);
        assert!(length >= 8);
        let (atom, rest) = data.split_at(length);
        if &atom[4..8] == tag {
            found.push(&atom[8..]);
        }
        data = rest;
    }
    found
}

fn only<'a>(data: &'a [u8], tag: &[u8; 4]) -> &'a [u8] {
    let found = boxes(data, tag);
    assert_eq!(found.len(), 1, "{tag:?}");
    found[0]
}

fn words(data: &[u8]) -> Vec<usize> {
    let (chunks, rest) = data.as_chunks::<4>();
    assert!(rest.is_empty());
    chunks.iter().map(|w| word(w, 0)).collect()
}

// Independently remove the AVC emulation prevention bytes, rejecting
// unescaped start codes and extra bits after rbsp_trailing_bits.
struct Reader {
    bytes: Vec<u8>,
    pos: usize,
}

impl Reader {
    fn new(nal: &[u8]) -> Self {
        let mut bytes = Vec::new();
        let mut zeros = 0;
        for (i, &byte) in nal.iter().enumerate() {
            if zeros == 2 {
                assert!(byte >= 3);
                if byte == 3 {
                    assert!(nal[i + 1] <= 3);
                    zeros = 0;
                    continue;
                }
            }
            bytes.push(byte);
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, width: usize) -> usize {
        let mut value = 0;
        for _ in 0..width {
            let bit = self.bytes[self.pos / 8] >> (7 - self.pos % 8) & 1;
            value = (value << 1) | usize::from(bit);
            self.pos += 1;
        }
        value
    }

    fn ue(&mut self) -> usize {
        let mut zeros = 0;
        while self.take(1) == 0 {
            zeros += 1;
        }
        (1 << zeros) + self.take(zeros) - 1
    }

    fn align(&mut self) {
        while !self.pos.is_multiple_of(8) {
            assert_eq!(self.take(1), 0);
        }
    }

    fn end(mut self) {
        assert_eq!(self.take(1), 1);
        self.align();
        assert_eq!(self.pos, self.bytes.len() * 8);
    }
}

fn parameters(data: &[u8], width: usize, height: usize) {
    let level = if width == 1920 { 40 } else { 51 };
    assert_eq!(&data[..6], &[1, 66, 0xc0, level, 0xff, 0xe1]);
    let sps_end = 8 + u16::from_be_bytes(data[6..8].try_into().unwrap()) as usize;
    let mut sps = Reader::new(&data[8..sps_end]);
    assert_eq!(sps.take(24), 0x6742c0);
    assert_eq!(sps.take(8), usize::from(level));
    assert_eq!([sps.ue(), sps.ue(), sps.ue(), sps.ue()], [0, 0, 2, 1]);
    assert_eq!(sps.take(1), 0);
    assert_eq!((sps.ue() + 1) * 16, width);
    let coded_height = (sps.ue() + 1) * 16;
    assert_eq!(coded_height, height.next_multiple_of(16));
    assert_eq!(sps.take(2), 3); // progressive and direct 8x8 inference
    let bottom = if sps.take(1) == 1 {
        assert_eq!([sps.ue(), sps.ue(), sps.ue()], [0; 3]);
        sps.ue()
    } else {
        0
    };
    assert_eq!(coded_height - 2 * bottom, height); // 4:2:0
    assert_eq!(sps.take(4), 0b1001); // VUI with video signal
    assert_eq!(sps.take(5), 0b10101);
    assert_eq!(sps.take(24), 0x010101); // BT.709
    assert_eq!(sps.take(2), 1);
    assert_eq!((sps.take(32), sps.take(32)), (1, 2)); // 1 fps
    assert_eq!(sps.take(5), 0b10000);
    sps.end();
    assert_eq!(data[sps_end], 1);
    let length = u16::from_be_bytes(data[sps_end + 1..sps_end + 3].try_into().unwrap());
    assert_eq!(sps_end + 3 + usize::from(length), data.len());
    let mut pps = Reader::new(&data[sps_end + 3..]);
    assert_eq!(pps.take(8), 0x68);
    assert_eq!(
        [
            pps.ue(),
            pps.ue(),
            pps.take(2),
            pps.ue(),
            pps.ue(),
            pps.ue()
        ],
        [0; 6]
    );
    assert_eq!(pps.take(3), 0); // no weighted prediction
    assert_eq!([pps.ue(), pps.ue(), pps.ue()], [0; 3]);
    assert_eq!(pps.take(3), 4); // deblocking control
    pps.end();
}

// Reconstruct each flat 4:2:0 block using only the two prediction modes
// allowed by this fixture. A missing row or a shortened slice must fail.
fn picture(mut bits: Reader, cols: usize, rows: usize) -> [u8; 3] {
    assert_eq!(bits.ue(), 25); // first block I_PCM
    bits.align();
    let mut color = [0; 3];
    for (plane, n) in color.iter_mut().zip([256, 64, 64]) {
        *plane = bits.take(8) as u8;
        for _ in 1..n {
            assert_eq!(bits.take(8), usize::from(*plane));
        }
    }
    let mut above = vec![None; cols];
    above[0] = Some(color);
    for address in 1..cols * rows {
        let x = address % cols;
        let y = address / cols;
        let predicted = match (bits.ue(), bits.ue()) {
            (1, 2) if y > 0 => above[x],     // vertical luma and chroma
            (2, 1) if x > 0 => above[x - 1], // horizontal
            _ => panic!("missing prediction or unexpected residual"),
        };
        assert_eq!(bits.ue(), 0); // mb_qp_delta
        // H.264 §9.2.1, Table 9-5. PCM counts as 16 nonzero coefficients,
        // so its two direct neighbours require the high-context VLC.
        if address == 1 || address == cols {
            assert_eq!(bits.take(6), 3);
        } else {
            assert_eq!(bits.take(1), 1);
        }
        assert_eq!(predicted, Some(color));
        above[x] = predicted;
    }
    bits.end();
    color
}

fn audio_chunks(track: &[u8], seconds: usize) -> Vec<usize> {
    let media = only(track, b"mdia");
    let times = only(media, b"mdhd");
    assert_eq!(
        (word(times, 12), word(times, 16)),
        (32_000, seconds * 32_000)
    );
    let table = only(only(media, b"minf"), b"stbl");
    let entry = only(&only(table, b"stsd")[8..], b"mp4a");
    assert_eq!(word(entry, 16), 1 << 16 | 16);
    assert_eq!(word(entry, 24), 32_000 << 16);
    let es = &only(&entry[28..], b"esds")[4..];
    assert_eq!(&es[..9], &[3, 25, 0, 2, 0, 4, 17, 0x40, 0x15]);
    // AudioSpecificConfig: AAC LC, rate index 5, mono, 1024 samples, no extensions.
    assert_eq!(&es[20..], &[5, 2, 0x12, 0x88, 6, 1, 2]);
    let count = seconds * 32_000 / 1024;
    assert_eq!(count * 1024, seconds * 32_000);
    assert_eq!(words(only(table, b"stts")), [0, 1, count, 1024]);
    assert_eq!(words(only(table, b"stsc")), [0, 1, 1, 125, 1]);
    assert_eq!(words(only(table, b"stsz")), [0, 4, count]);
    words(only(table, b"stco"))
}

fn decode(bytes: &[u8], width: usize, height: usize, seconds: usize) -> Vec<[u8; 3]> {
    let moov = only(bytes, b"moov");
    let tracks = boxes(moov, b"trak");
    assert_eq!(tracks.len(), 2);
    for (index, track) in tracks.iter().enumerate() {
        let header = only(track, b"tkhd");
        assert_eq!(word(header, 12), index + 1);
        assert_eq!(word(header, 20), seconds * 1000);
    }
    let audio = audio_chunks(tracks[1], seconds);
    let mdia = only(tracks[0], b"mdia");
    for header in [only(moov, b"mvhd"), only(mdia, b"mdhd")] {
        assert_eq!((word(header, 12), word(header, 16)), (1000, seconds * 1000));
    }
    let stbl = only(only(mdia, b"minf"), b"stbl");
    let avc = only(&only(stbl, b"stsd")[8..], b"avc1");
    assert_eq!(word(avc, 24), (width << 16) | height);
    parameters(only(&avc[78..], b"avcC"), width, height);
    assert_eq!(words(only(stbl, b"stts")), [0, 1, seconds, 1000]);
    assert_eq!(words(only(stbl, b"stsc")), [0, 1, 1, 4, 1]);
    let sync = words(only(stbl, b"stss"));
    assert_eq!(&sync[..2], &[0, seconds / 10]);
    assert!(sync[2..].iter().copied().eq((1..=seconds).step_by(10)));
    let sizes = words(only(stbl, b"stsz"));
    assert_eq!(&sizes[..3], &[0, 0, seconds]);
    assert_eq!(sizes.len(), seconds + 3);
    let video = words(only(stbl, b"stco"));
    for offsets in [&video, &audio] {
        assert_eq!(&offsets[..2], &[0, seconds / 4]);
        assert_eq!(offsets.len(), seconds / 4 + 2);
    }
    let mut samples = only(bytes, b"mdat");
    let mut colors = Vec::new();
    for (t, &size) in sizes[3..].iter().enumerate() {
        let chunk = t / 4 + 2;
        if t % 4 == 0 {
            assert_eq!(video[chunk], bytes.len() - samples.len());
        }
        let (sample, rest) = samples.split_at(size);
        samples = rest;
        assert_eq!(word(sample, 0), size - 4);
        let key = t.is_multiple_of(10);
        assert_eq!(sample[4], if key { 0x65 } else { 0x41 });
        let mut bits = Reader::new(&sample[5..]);
        assert_eq!(
            [bits.ue(), bits.ue(), bits.ue()],
            [0, if key { 2 } else { 0 }, 0]
        );
        assert_eq!(bits.take(4), t % 10);
        if key {
            assert_eq!(bits.ue(), (t / 10) % 2);
            assert_eq!(bits.take(2), 0);
        } else {
            assert_eq!(bits.take(3), 0);
        }
        assert_eq!((bits.ue(), bits.ue()), (0, 1));
        let (cols, rows) = (width / 16, height.div_ceil(16));
        if key {
            colors.push(picture(bits, cols, rows));
        } else {
            assert_eq!(bits.ue(), cols * rows); // P-skip covers every block
            bits.end();
        }
        if t % 4 == 3 {
            assert_eq!(audio[chunk], bytes.len() - samples.len());
            let (sound, rest) = samples.split_at(125 * 4);
            for frame in words(sound) {
                assert_eq!(frame >> 25, 0); // single channel, instance 0
                assert_eq!((frame >> 3) & 0x3fff, 0); // no coded bands or tools
                assert_eq!(frame & 7, 7); // ID_END
            }
            samples = rest;
        }
    }
    assert!(samples.is_empty());
    colors
}

#[test]
fn all_macroblocks_reconstruct_the_same_sequence_except_for_the_removed_scene() {
    let temp = Workspace::new("decode");
    let dir = temp.generate("films");
    let read = |name| fs::read(dir.join(name)).unwrap();
    let hd = decode(&read(HD), 1920, 1080, 720);
    let uhd = decode(&read(UHD), 3840, 2160, 720);
    let short = decode(&read(SHORT), 3840, 2160, 480);
    assert_eq!(hd, uhd);
    assert_eq!(hd[18], [173, 47, 166]); // amber at 03:00
    assert_eq!(hd[36], [151, 69, 48]); // green at 06:00
    assert_eq!(
        hd.iter().collect::<std::collections::BTreeSet<_>>().len(),
        72
    );
    assert_eq!(short, [&hd[..12], &hd[36..]].concat());
}

#[test]
fn repeated_generation_is_compact_and_deterministic() {
    let temp = Workspace::new("bytes");
    let first = temp.generate("first");
    let second = temp.generate("second");
    for (name, limit) in [(HD, 800_000), (UHD, 2_500_000), (SHORT, 1_700_000)] {
        let data = fs::read(first.join(name)).unwrap();
        assert!(data.len() < limit, "oversized fixture {name}");
        assert!(
            data == fs::read(second.join(name)).unwrap(),
            "unstable output {name}"
        );
    }
}
