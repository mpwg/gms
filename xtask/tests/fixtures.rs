// SPDX-License-Identifier: AGPL-3.0-or-later

//! Independent controls for the GMS swatch clips, revision 1.
//! ISO/IEC 14496-12:2026 and 14496-15:2024, RFC 9559 (2024),
//! ITU-T H.264 (08/2024) §§7.3, 7.4 and 8.3.5.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use gms_media::{Kind, mkv, mp4};

const AMBER: &str = "Movies/Amber (2025)/Amber (2025).mp4";
const BLUE: &str = "Shows/Blue (2025)/Season 01/Blue (2025) - S01E01.mkv";

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("gms-fixtures-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn run(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fixtures"))
        .arg(path)
        .output()
        .unwrap()
}

fn generate(path: &Path) -> [Vec<u8>; 2] {
    let output = run(path);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    [AMBER, BLUE].map(|file| fs::read(path.join(file)).expect("missing generated clip"))
}

#[test]
fn generates_two_silent_clips_with_known_seek_times() {
    let dir = Scratch::new("tracks");
    let [movie, episode] = generate(&dir.0.join("library"));
    for (bytes, codec, inspection) in [
        (
            &movie,
            "avc1",
            mp4::inspect(&mut Cursor::new(&movie), 4096).unwrap(),
        ),
        (
            &episode,
            "V_MPEG4/ISO/AVC",
            mkv::inspect(&mut Cursor::new(&episode), 4096).unwrap(),
        ),
    ] {
        assert!(bytes.len() > 2048);
        assert_eq!(inspection.duration, Some(Duration::from_secs(2)));
        assert_eq!(inspection.tracks.len(), 1);
        let track = &inspection.tracks[0];
        assert_eq!((track.number, track.kind), (1, Kind::Video));
        assert_eq!(track.codec.as_deref(), Some(codec));
        let video = track.video.as_ref().unwrap();
        assert_eq!((video.width, video.height), (Some(64), Some(48)));
        assert_eq!(inspection.seek_points.len(), 16);
        for (frame, point) in inspection.seek_points.iter().enumerate() {
            assert_eq!(point.track, 1);
            assert_eq!(point.time, Duration::from_millis(frame as u64 * 125));
            assert!(point.offset < bytes.len() as u64);
        }
    }
}

#[test]
fn existing_library_is_untouched_and_extra_arguments_are_rejected() {
    let dir = Scratch::new("occupied");
    let file = dir.0.join(AMBER);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, b"keep").unwrap();
    assert!(!run(&dir.0).status.success());
    assert_eq!(fs::read(file).unwrap(), b"keep");
    assert!(!dir.0.join("Shows").exists());
    let unused = dir.0.join("unused");
    let result = Command::new(env!("CARGO_BIN_EXE_fixtures"))
        .arg(&unused)
        .arg("extra")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!unused.exists());
}

#[test]
fn output_is_repeatable_and_identifies_source_rights_and_reference_metadata() {
    let dir = Scratch::new("repeat");
    let first = dir.0.join("first");
    let output = run(&first);
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["version"], 1);
    assert_eq!(report["source"], "GMS original synthetic swatches");
    assert_eq!(report["rights"], "AGPL-3.0-or-later");
    assert_eq!(
        report["video"]["profile"],
        "H.264 Constrained Baseline Level 1.3"
    );
    assert_eq!(report["video"]["frames"], 16);
    assert_eq!(report["video"]["duration_ms"], 2000);
    assert_eq!(report["video"]["interval_ms"], 125);
    let second = generate(&dir.0.join("second"));
    for (i, path) in [AMBER, BLUE].iter().enumerate() {
        let bytes = fs::read(first.join(path)).unwrap();
        assert_eq!(&report["clips"][i]["path"], path);
        assert_eq!(report["clips"][i]["bytes"], bytes.len());
        assert_eq!(bytes, second[i]);
    }
}

// Read the lengths in the generated files independently of the media inspector.
fn take<'a>(input: &mut &'a [u8], n: usize) -> &'a [u8] {
    input.split_off(..n).expect("field crosses parent boundary")
}

fn integer(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .fold(0, |value, &byte| (value << 8) | usize::from(byte))
}

fn boxes(mut input: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut result = Vec::new();
    while !input.is_empty() {
        let len = integer(take(&mut input, 4));
        let id = take(&mut input, 4);
        assert!(len >= 8);
        result.push((id, take(&mut input, len - 8)));
    }
    result
}

fn child<'a>(input: &'a [u8], id: &[u8; 4]) -> &'a [u8] {
    boxes(input)
        .into_iter()
        .find(|&(key, _)| key == id)
        .unwrap()
        .1
}

fn elements(mut input: &[u8]) -> Vec<(usize, &[u8])> {
    let mut result = Vec::new();
    while !input.is_empty() {
        let width = 1 + input[0].leading_zeros() as usize;
        assert!(width <= 4);
        let id = integer(take(&mut input, width));
        let width = 1 + input[0].leading_zeros() as usize;
        assert!(width <= 8);
        let mask = (1 << (7 * width)) - 1;
        let size = integer(take(&mut input, width)) & mask;
        assert_ne!(size, mask, "expected a finite element");
        result.push((id, take(&mut input, size)));
    }
    result
}

fn element(input: &[u8], id: usize) -> &[u8] {
    elements(input)
        .into_iter()
        .find(|&(key, _)| key == id)
        .unwrap()
        .1
}

fn check_configuration(mut bytes: &[u8]) {
    // ISO/IEC 14496-15 AVCDecoderConfigurationRecord with 4-byte NAL lengths.
    assert_eq!(take(&mut bytes, 6), [1, 66, 0xc0, 13, 0xff, 0xe1]);
    let size = integer(take(&mut bytes, 2));
    let sps = take(&mut bytes, size);
    assert_eq!(&sps[..4], [0x67, 66, 0xc0, 13]);
    let mut raw = Vec::new();
    let mut zeros = 0;
    for &byte in &sps[4..] {
        if zeros == 2 {
            assert!(byte >= 3, "missing emulation prevention byte");
            if byte == 3 {
                zeros = 0;
                continue;
            }
        }
        raw.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    let bits: String = raw.iter().map(|b| format!("{b:08b}")).collect();
    // Hand-derived Exp-Golomb values for SPS 0, POC type 2, one reference,
    // a 4×3 progressive macroblock grid, BT.709 and one tick at 16 Hz per field.
    assert_eq!(
        bits,
        concat!(
            "1",
            "1",
            "011",
            "010",
            "0",
            "00100",
            "011",
            "1101",
            "00110101",
            "00000001",
            "00000001",
            "00000001",
            "01",
            "00000000000000000000000000000001",
            "00000000000000000000000000010000",
            "100001000"
        )
    );
    // One PPS. CAVLC, no slice groups, deblocking control in the slice.
    assert_eq!(bytes, [1, 0, 4, 0x68, 0xce, 0x3c, 0x80]);
}

fn check_picture(mut sample: &[u8], frame: usize, palette: &[u8; 16], cb: u8, cr: u8) {
    // One IDR slice, frame_num 0, alternating idr_pic_id, no deblocking.
    // 12 I_PCM macroblocks with 256 Y, 64 Cb and 64 Cr samples each.
    assert_eq!(integer(take(&mut sample, 4)), 4636);
    let prefix = if frame.is_multiple_of(2) {
        [0x65, 0xb8, 0x4a, 0x0d, 0]
    } else {
        [0x65, 0xb8, 0x22, 0x83, 0x40]
    };
    assert_eq!(take(&mut sample, 5), prefix);
    for (block, &luma) in palette.iter().cycle().skip(frame).take(12).enumerate() {
        if block > 0 {
            assert_eq!(take(&mut sample, 2), [0x0d, 0]);
        }
        assert_eq!(take(&mut sample, 256), [luma; 256]);
        assert_eq!(take(&mut sample, 64), [cb; 64]);
        assert_eq!(take(&mut sample, 64), [cr; 64]);
    }
    assert_eq!(sample, [0x80], "missing slice stop bit or surplus data");
}

#[test]
fn mp4_tables_bound_all_sixteen_amber_idr_pictures() {
    let dir = Scratch::new("mp4");
    let [movie, _] = generate(&dir.0.join("library"));
    let mut table = movie.as_slice();
    for tag in [b"moov", b"trak", b"mdia", b"minf", b"stbl"] {
        table = child(table, tag);
    }
    let avc = child(&child(table, b"stsd")[8..], b"avc1");
    check_configuration(child(&avc[78..], b"avcC"));
    let data = child(&movie, b"mdat");
    assert_eq!(data.len(), 16 * 4640);
    let result = mp4::inspect(&mut Cursor::new(&movie), 4096).unwrap();
    for (frame, sample) in data.as_chunks::<4640>().0.iter().enumerate() {
        let offset = result.seek_points[frame].offset as usize;
        assert_eq!(offset, movie.len() - data.len() + 4640 * frame);
        check_picture(
            sample,
            frame,
            &[
                134, 138, 142, 146, 150, 154, 158, 162, 166, 170, 174, 178, 182, 186, 190, 194,
            ],
            70,
            148,
        );
    }
}

#[test]
fn mkv_cues_point_to_the_sixteen_blue_keyframes() {
    let dir = Scratch::new("mkv");
    let [_, episode] = generate(&dir.0.join("library"));
    let segment = element(&episode, 0x18538067);
    let tracks = element(segment, 0x1654ae6b);
    let entry = element(tracks, 0xae);
    check_configuration(element(entry, 0x63a2));
    assert_eq!(integer(element(entry, 0x23e383)), 125_000_000);
    let clusters: Vec<_> = elements(segment)
        .into_iter()
        .filter(|(id, _)| *id == 0x1f43b675)
        .collect();
    assert_eq!(clusters.len(), 16);
    let result = mkv::inspect(&mut Cursor::new(&episode), 4096).unwrap();
    for (frame, (_, cluster)) in clusters.iter().enumerate() {
        let offset = result.seek_points[frame].offset as usize;
        assert_eq!(&episode[offset..offset + 4], &0x1f43b675_u32.to_be_bytes());
        assert_eq!(elements(&episode[offset..])[0].1, *cluster);
        assert_eq!(integer(element(cluster, 0xe7)), frame * 125);
        let mut block = element(cluster, 0xa3);
        assert_eq!(take(&mut block, 4), [0x81, 0, 0, 0x80]);
        check_picture(
            block,
            frame,
            &[
                84, 88, 92, 96, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144,
            ],
            169,
            100,
        );
    }
}
