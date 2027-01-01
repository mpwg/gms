// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local structural checks of GMS long movie v1 for #6. Sources:
//! ISO/IEC 14496-12:2026 sample tables, 14496-15:2024 AVC samples,
//! 14496-3:2019 subparts 1 and 4 (AAC LC), ITU-T H.264 (08/2024) §7.3.
//! These checks do not substitute for the device handoff in #6.

use gms_media::{Kind, mp4};
use std::{
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::Duration,
};

struct Workspace(PathBuf);

impl Workspace {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("gms-long-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn generate(&self, name: &str) -> Vec<u8> {
        let path = self.0.join(name);
        let output = run(&[&path]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(path.is_file(), "missing MP4 output");
        let bytes = fs::read(path).unwrap();
        let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(metadata["bytes"], bytes.len());
        assert_eq!(metadata["duration_seconds"], 3860);
        assert_eq!(metadata["stop_seconds"], 1930);
        assert_eq!(metadata["audio"]["silent"], true);
        assert_eq!(metadata["rights"], "AGPL-3.0-or-later");
        bytes
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn run(args: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_long_movie"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn midpoint_is_a_sync_picture_and_both_tracks_end_at_64m20s() {
    let dir = Workspace::new("tracks");
    let bytes = dir.generate("Test Film.mp4");
    let movie = mp4::inspect(&mut Cursor::new(&bytes), 64 * 1024).unwrap();
    let end = Some(Duration::from_secs(3860));
    assert_eq!(movie.duration, end);
    assert_eq!(movie.tracks.len(), 2);
    let video = &movie.tracks[0];
    assert_eq!(video.kind, Kind::Video);
    assert_eq!(video.codec.as_deref(), Some("avc1"));
    assert_eq!(video.duration, end);
    let audio = &movie.tracks[1];
    assert_eq!(audio.kind, Kind::Audio);
    assert_eq!(audio.codec.as_deref(), Some("mp4a"));
    assert_eq!(audio.profile.as_deref(), Some("AAC LC"));
    assert_eq!(audio.duration, end);
    let points: Vec<_> = movie
        .seek_points
        .iter()
        .filter(|p| p.track == video.number)
        .collect();
    assert_eq!(points.len(), 386);
    assert_eq!(points[193].time, Duration::from_secs(1930));
    for (n, point) in points.iter().enumerate() {
        assert_eq!(point.time, Duration::from_secs(10 * n as u64));
        assert_eq!(bytes[point.offset as usize + 4] & 31, 5);
    }
}

#[test]
fn requires_one_new_file_and_never_replaces_existing_bytes() {
    let dir = Workspace::new("cli");
    let path = dir.0.join("existing.mp4");
    let unused = dir.0.join("unused.mp4");
    fs::write(&path, b"preserve").unwrap();
    assert!(!run(&[&path]).status.success());
    assert_eq!(fs::read(path).unwrap(), b"preserve");
    assert!(!run(&[]).status.success());
    assert!(!run(&[&unused, &unused]).status.success());
    assert!(!unused.exists());
}

#[test]
fn repeated_generation_is_compact_and_deterministic() {
    let dir = Workspace::new("repeat");
    let a = dir.generate("first.mp4");
    assert!(a.len() < 2 * 1024 * 1024);
    assert!(a == dir.generate("second.mp4"));
}

// Walk the generated boxes independently of gms-media. Verify that every byte
// in mdat belongs to the expected track and that no sync point lands on audio.
fn word(bytes: &[u8], at: usize) -> usize {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize
}

fn boxes<'a>(mut bytes: &'a [u8], tag: &[u8; 4]) -> Vec<&'a [u8]> {
    let mut found = Vec::new();
    while !bytes.is_empty() {
        let size = word(bytes, 0);
        assert!(size >= 8);
        let (atom, rest) = bytes.split_at(size);
        if &atom[4..8] == tag {
            found.push(&atom[8..]);
        }
        bytes = rest;
    }
    found
}

fn child<'a>(bytes: &'a [u8], tag: &[u8; 4]) -> &'a [u8] {
    let matches = boxes(bytes, tag);
    assert_eq!(matches.len(), 1, "{tag:?}");
    matches[0]
}

fn table(track: &[u8], timescale: usize, duration: usize) -> &[u8] {
    assert_eq!(word(child(track, b"tkhd"), 20), 3_860_000);
    let media = child(track, b"mdia");
    let header = child(media, b"mdhd");
    assert_eq!((word(header, 12), word(header, 16)), (timescale, duration));
    child(child(media, b"minf"), b"stbl")
}

fn words(bytes: &[u8]) -> Vec<usize> {
    let (chunks, rest) = bytes.as_chunks::<4>();
    assert!(rest.is_empty());
    chunks.iter().map(|w| word(w, 0)).collect()
}

fn check_aac_config(audio: &[u8]) {
    let entry = child(&child(audio, b"stsd")[8..], b"mp4a");
    assert_eq!(word(entry, 16), 1 << 16 | 16);
    assert_eq!(word(entry, 24), 32_000 << 16);
    let descriptor = &child(&entry[28..], b"esds")[4..];
    assert_eq!(descriptor.len(), 27);
    assert_eq!(&descriptor[..9], &[3, 25, 0, 2, 0, 4, 17, 0x40, 0x15]);
    assert_eq!(&descriptor[20..22], &[5, 2]);
    let config = u16::from_be_bytes(descriptor[22..24].try_into().unwrap());
    assert_eq!(config >> 11, 2); // AAC LC
    assert_eq!((config >> 7) & 15, 5); // 32 kHz
    assert_eq!((config >> 3) & 15, 1); // mono
    assert_eq!(config & 7, 0); // 1024 samples, no core coder, no extensions
    assert_eq!(&descriptor[24..], &[6, 1, 2]);
}

struct Bits<'a>(&'a [u8], usize);

impl Bits<'_> {
    fn read(&mut self, n: usize) -> usize {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | usize::from((self.0[self.1 / 8] >> (7 - self.1 % 8)) & 1);
            self.1 += 1;
        }
        v
    }

    fn ue(&mut self) -> usize {
        let mut n = 0;
        while self.read(1) == 0 {
            n += 1;
        }
        (1 << n) - 1 + self.read(n)
    }
}

fn check_video_sample(sample: &[u8], second: usize) -> Option<(u8, u8)> {
    assert_eq!(word(sample, 0), sample.len() - 4);
    let idr = second.is_multiple_of(10);
    assert_eq!(sample[4] & 31, if idr { 5 } else { 1 });
    let mut bits = Bits(&sample[5..], 0);
    assert_eq!(bits.ue(), 0);
    assert_eq!(bits.ue(), if idr { 2 } else { 0 });
    assert_eq!(bits.ue(), 0);
    assert_eq!(bits.read(4), second % 10);
    if idr {
        assert_eq!(bits.ue(), second / 10 % 2);
        assert_eq!(bits.read(2), 0);
    } else {
        assert_eq!(bits.read(3), 0);
    }
    assert_eq!(bits.ue(), 0); // unchanged QP
    assert_eq!(bits.ue(), 1); // no deblocking
    if !idr {
        assert_eq!(bits.ue(), 8); // all 8 macroblocks skipped
        assert_eq!(bits.read(1), 1);
        assert_eq!(bits.read(8 * bits.0.len() - bits.1), 0);
        return None;
    }
    assert_eq!(bits.ue(), 25); // first I_PCM macroblock
    let luma = bits.1.div_ceil(8);
    Some((bits.0[luma + 256], bits.0[luma + 320]))
}

#[test]
fn sample_tables_cover_both_tracks_and_silence_has_no_coded_bands() {
    let dir = Workspace::new("syntax");
    let bytes = dir.generate("timeline.mp4");
    let moov = child(&bytes, b"moov");
    let mvhd = child(moov, b"mvhd");
    assert_eq!((word(mvhd, 12), word(mvhd, 16)), (1000, 3_860_000));
    let tracks = boxes(moov, b"trak");
    assert_eq!(tracks.len(), 2);
    let video = table(tracks[0], 1000, 3_860_000);
    let audio = table(tracks[1], 32_000, 123_520_000);
    check_aac_config(audio);
    assert_eq!(words(child(video, b"stts")), [0, 1, 3860, 1000]);
    assert_eq!(words(child(audio, b"stts")), [0, 1, 120625, 1024]);
    assert_eq!(words(child(video, b"stsc")), [0, 1, 1, 4, 1]);
    assert_eq!(words(child(audio, b"stsc")), [0, 1, 1, 125, 1]);
    let keys = words(child(video, b"stss"));
    assert_eq!(&keys[..2], &[0, 386]);
    assert!(keys[2..].iter().copied().eq((1..=3860).step_by(10)));
    let sizes = words(child(video, b"stsz"));
    assert_eq!(&sizes[..3], &[0, 0, 3860]);
    assert_eq!(sizes.len(), 3863);
    assert_eq!(words(child(audio, b"stsz")), [0, 4, 120625]);
    let video_chunks = words(child(video, b"stco"));
    let audio_chunks = words(child(audio, b"stco"));
    for chunks in [&video_chunks, &audio_chunks] {
        assert_eq!(&chunks[..2], &[0, 965]);
        assert_eq!(chunks.len(), 967);
    }

    let mut cursor = bytes.len() - child(&bytes, b"mdat").len();
    let mut colors = std::collections::BTreeSet::new();
    for index in 0..965 {
        assert_eq!(video_chunks[index + 2], cursor);
        for second in 4 * index..4 * index + 4 {
            let end = cursor + sizes[second + 3];
            if let Some(color) = check_video_sample(&bytes[cursor..end], second) {
                if second % 60 == 0 {
                    assert!(colors.insert(color));
                }
                if second == 1930 {
                    assert_eq!(color, (68, 65));
                }
            }
            cursor = end;
        }
        assert_eq!(audio_chunks[index + 2], cursor);
        for _ in 0..125 {
            let frame = word(&bytes, cursor);
            assert_eq!(frame >> 25, 0); // SCE, instance 0
            assert_eq!((frame >> 3) & 0x3fff, 0); // long window, max_sfb=0, no tools
            assert_eq!(frame & 7, 7); // ID_END
            cursor += 4;
        }
    }
    assert_eq!(colors.len(), 65);
    assert_eq!(cursor, bytes.len());
}
