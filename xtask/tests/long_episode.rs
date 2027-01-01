// SPDX-License-Identifier: AGPL-3.0-or-later

//! #6 T2, synthetic GMS episode v1. Local structure and timing checks.
//! RFC 8794 §§4–6, RFC 9559 §§5, 10, 22 and Matroska Codec Mappings
//! (https://www.matroska.org/technical/codec_specs.html), ISO/IEC 14496-3:2019
//! subparts 1 and 4 (AAC LC), ITU-T H.264 (08/2024) §§7.3, 8.4.

use gms_media::{Kind, mkv};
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
        let path = std::env::temp_dir().join(format!("gms-episode-{}-{name}", std::process::id()));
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
        assert!(path.is_file(), "missing Matroska output");
        let bytes = fs::read(&path).unwrap();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["duration_seconds"], 1920);
        assert_eq!(report["stop_seconds"], 960);
        assert_eq!(report["rights"], "AGPL-3.0-or-later");
        assert_eq!(report["bytes"], bytes.len());
        bytes
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn run(args: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_long_episode"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn the_16_minute_stop_is_a_video_cue_halfway_through_the_episode() {
    let dir = Workspace::new("tracks");
    let bytes = dir.generate("Test - S01E01.mkv");
    let episode = mkv::inspect(&mut Cursor::new(&bytes), 32 * 1024).unwrap();
    assert_eq!(episode.duration, Some(Duration::from_secs(1920)));
    assert_eq!(episode.tracks.len(), 2);
    let video = &episode.tracks[0];
    assert_eq!((video.number, video.kind), (1, Kind::Video));
    assert_eq!(video.codec.as_deref(), Some("V_MPEG4/ISO/AVC"));
    let picture = video.video.as_ref().unwrap();
    assert_eq!((picture.width, picture.height), (Some(32), Some(32)));
    let audio = &episode.tracks[1];
    assert_eq!((audio.number, audio.kind), (2, Kind::Audio));
    assert_eq!(audio.codec.as_deref(), Some("A_AAC"));
    let sound = audio.audio.as_ref().unwrap();
    assert_eq!((sound.channels, sound.sample_rate), (Some(1), Some(32_000)));
    assert_eq!(episode.seek_points.len(), 480);
    assert_eq!(episode.seek_points[240].time, Duration::from_secs(960));
    for (n, cue) in episode.seek_points.iter().enumerate() {
        assert_eq!(cue.track, 1);
        assert_eq!(cue.time, Duration::from_secs(4 * n as u64));
        let offset = cue.offset as usize;
        assert_eq!(&bytes[offset..offset + 4], &[0x1f, 0x43, 0xb6, 0x75]);
    }
}

#[test]
fn missing_or_extra_arguments_and_an_occupied_path_are_rejected() {
    let dir = Workspace::new("occupied");
    let file = dir.0.join("existing.mkv");
    let unused = dir.0.join("unused.mkv");
    fs::write(&file, b"preserve").unwrap();
    assert!(!run(&[&file]).status.success());
    assert_eq!(fs::read(&file).unwrap(), b"preserve");
    assert!(!run(&[]).status.success());
    assert!(!run(&[&unused, &file]).status.success());
    assert!(!unused.exists());
    assert!(!run(&[&dir.0]).status.success());
    let missing_parent = dir.0.join("missing");
    assert!(!run(&[&missing_parent.join("episode.mkv")]).status.success());
    assert!(!missing_parent.exists());
}

#[test]
fn small_and_reproducible_across_output_paths() {
    let dir = Workspace::new("repeat");
    let first = dir.generate("first.mkv");
    assert!(first.len() < 2 * 1024 * 1024);
    assert!(first == dir.generate("second.mkv"));
}

// Walk all EBML boundaries and block timestamps separately from gms-media.
fn uint(bytes: &[u8]) -> usize {
    bytes.iter().fold(0, |n, b| (n << 8) | usize::from(*b))
}

fn vint(bytes: &mut &[u8], id: bool) -> usize {
    let width = bytes[0].leading_zeros() as usize + 1;
    assert!(width <= 4);
    let value = uint(bytes.split_off(..width).unwrap());
    if id {
        return value;
    }
    let mask = (1 << (7 * width)) - 1;
    assert_ne!(value & mask, mask, "unexpected unbounded element");
    value & mask
}

fn next<'a>(bytes: &mut &'a [u8]) -> (usize, &'a [u8]) {
    let id = vint(bytes, true);
    let n = vint(bytes, false);
    (id, bytes.split_off(..n).expect("element overran parent"))
}

fn children(mut bytes: &[u8], id: usize) -> Vec<&[u8]> {
    let mut list = Vec::new();
    while !bytes.is_empty() {
        let (tag, data) = next(&mut bytes);
        if tag == id {
            list.push(data);
        }
    }
    list
}

fn child(bytes: &[u8], id: usize) -> &[u8] {
    let found = children(bytes, id);
    assert_eq!(found.len(), 1, "expected one {id:x} element");
    found[0]
}

fn check_tracks(tracks: &[u8]) {
    let entries = children(tracks, 0xae);
    assert_eq!(entries.len(), 2);
    for (number, track) in [1, 2].into_iter().zip(&entries) {
        assert_eq!(uint(child(track, 0xd7)), number);
        assert_eq!(uint(child(track, 0x73c5)), number);
        assert_eq!(uint(child(track, 0x9c)), 0);
    }
    assert_eq!(uint(child(entries[0], 0x23e383)), 1_000_000_000);
    assert_eq!(uint(child(entries[1], 0x23e383)), 32_000_000);
    let avc = child(entries[0], 0x63a2);
    assert_eq!(&avc[..6], &[1, 66, 0xc0, 13, 0xff, 0xe1]);
    let asc = child(entries[1], 0x63a2);
    assert_eq!(asc.len(), 2);
    assert_eq!(uint(asc) >> 11, 2); // AAC LC
    assert_eq!((uint(asc) >> 7) & 15, 5); // 32 kHz
    assert_eq!(uint(asc) & 127, 8); // mono with 1024 samples, no optional tools
}

fn check_picture(sample: &[u8], flags: u8, second: usize) {
    assert_eq!(uint(&sample[..4]), sample.len() - 4);
    if second.is_multiple_of(4) {
        assert_eq!(flags, 0x80);
        assert_eq!(sample[4] & 31, 5);
        // First I_PCM macroblock starts after the slice and macroblock headers.
        let chroma = (sample[9 + 256], sample[9 + 320]);
        if second == 960 {
            assert_eq!(chroma, (179, 187));
        } else {
            assert_ne!(chroma, (179, 187));
        }
    } else {
        assert_eq!(flags, 0);
        assert_eq!(sample[4] & 31, 1);
        assert_eq!(usize::from(sample[5] >> 1) & 15, second % 4);
        // ue(4) skips all four macroblocks, followed by rbsp_stop_one_bit.
        assert_eq!(uint(&sample[6..]) & 0x3ff, 0b0010110000);
    }
}

#[test]
fn cues_land_on_idrs_and_60000_silent_access_units_cover_the_same_interval() {
    let dir = Workspace::new("syntax");
    let bytes = dir.generate("timeline.mkv");
    let segment = child(&bytes, 0x18538067);
    let info = child(segment, 0x1549a966);
    assert_eq!(uint(child(info, 0x2ad7b1)), 1_000_000);
    let duration = f64::from_be_bytes(child(info, 0x4489).try_into().unwrap());
    assert_eq!(duration, 1_920_000.0);
    check_tracks(child(segment, 0x1654ae6b));
    let cues = children(child(segment, 0x1c53bb6b), 0xbb);
    assert_eq!(cues.len(), 480);
    let mut input = segment;
    let (mut video, mut audio, mut clusters) = (0, 0, 0);
    while !input.is_empty() {
        let offset = segment.len() - input.len();
        let (tag, mut cluster) = next(&mut input);
        if tag != 0x1f43b675 {
            continue;
        }
        let cue = cues[clusters];
        let time = clusters * 4000;
        assert_eq!(uint(child(cue, 0xb3)), time);
        let location = child(cue, 0xb7);
        assert_eq!(uint(child(location, 0xf7)), 1);
        assert_eq!(uint(child(location, 0xf1)), offset);
        let (id, ts) = next(&mut cluster);
        assert_eq!((id, uint(ts)), (0xe7, time));
        let mut previous = 0;
        let mut first = true;
        while !cluster.is_empty() {
            let (id, block) = next(&mut cluster);
            assert_eq!(id, 0xa3);
            let relative = uint(&block[1..3]);
            assert!((previous..4000).contains(&relative));
            previous = relative;
            if first {
                assert_eq!(&block[..4], &[0x81, 0, 0, 0x80]);
                first = false;
            }
            match block[0] {
                0x81 => {
                    assert_eq!(time + relative, 1000 * video);
                    check_picture(&block[4..], block[3], video);
                    video += 1;
                }
                0x82 => {
                    assert_eq!(time + relative, 32 * audio);
                    assert_eq!(block.len(), 8);
                    assert_eq!(block[3], 0x80);
                    let frame = uint(&block[4..]);
                    assert_eq!(frame >> 25, 0); // ID_SCE, instance zero
                    assert_eq!((frame >> 3) & 0x3fff, 0); // long window, no spectral bands, no tools
                    assert_eq!(frame & 7, 7); // ID_END
                    audio += 1;
                }
                _ => panic!("unknown track number"),
            }
        }
        clusters += 1;
    }
    assert_eq!((clusters, video, audio), (480, 1920, 60000));
}
