// SPDX-License-Identifier: AGPL-3.0-or-later

//! #63 remux fixture. RFC 8794 §§4–6, RFC 9559 §§5 and 10, Matroska
//! Codec Mappings, ISO/IEC 14496-15:2024, ISO/IEC 14496-3:2019 parts 1 and 4.

#[path = "support/ebml.rs"]
mod ebml;
use ebml::{child, children, uint};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Workspace(PathBuf);

impl Workspace {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("gms-remux-{}-{name}", std::process::id()));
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
        fs::read(path).unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn run(args: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_remux_fixture"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn requires_one_new_output_file() {
    let dir = Workspace::new("paths");
    let existing = dir.0.join("existing.mkv");
    let unused = dir.0.join("unused.mkv");
    fs::write(&existing, b"preserve").unwrap();
    assert!(!run(&[&existing]).status.success());
    assert_eq!(fs::read(&existing).unwrap(), b"preserve");
    assert!(!run(&[]).status.success());
    assert!(!run(&[&unused, &existing]).status.success());
    assert!(!unused.exists());
}

#[test]
fn repeatable_eight_second_avc_and_two_mono_aac_tracks() {
    let dir = Workspace::new("tracks");
    let bytes = dir.generate("first.mkv");
    assert!(bytes == dir.generate("second.mkv"));
    assert_eq!(child(child(&bytes, 0x1a45dfa3), 0x4282), b"matroska");
    let segment = child(&bytes, 0x18538067);
    let info = child(segment, 0x1549a966);
    assert_eq!(uint(child(info, 0x2ad7b1)), 1_000_000);
    assert_eq!(child(info, 0x4489), 8000_f64.to_be_bytes());
    let tracks = children(child(segment, 0x1654ae6b), 0xae);
    assert_eq!(tracks.len(), 3);
    for (index, track) in tracks.into_iter().enumerate() {
        assert_eq!(uint(child(track, 0xd7)), index + 1);
        assert_eq!(uint(child(track, 0x9c)), 0);
        if index == 0 {
            assert_eq!(uint(child(track, 0x83)), 1);
            assert_eq!(uint(child(track, 0x23e383)), 1_000_000_000);
            assert_eq!(child(track, 0x86), b"V_MPEG4/ISO/AVC");
            assert_eq!(&child(track, 0x63a2)[..6], &[1, 0x42, 0xc0, 13, 0xff, 0xe1]);
            let picture = child(track, 0xe0);
            assert_eq!(uint(child(picture, 0xb0)), 32);
            assert_eq!(uint(child(picture, 0xba)), 32);
        } else {
            assert_eq!(uint(child(track, 0x83)), 2);
            assert_eq!(uint(child(track, 0x23e383)), 32_000_000);
            assert_eq!(child(track, 0x86), b"A_AAC");
            assert_eq!(child(track, 0x63a2), [0x12, 0x88]);
            let audio = child(track, 0xe1);
            assert_eq!(child(audio, 0xb5), 32_000_f64.to_be_bytes());
            assert_eq!(uint(child(audio, 0x9f)), 1);
        }
    }
}

#[test]
fn interleaved_idrs_and_distinct_pulses_start_at_zero_and_one_second() {
    let dir = Workspace::new("blocks");
    let bytes = dir.generate("blocks.mkv");
    let mut counts = [0; 3];
    let mut previous = 0;
    let mut pictures = BTreeSet::new();
    for cluster in children(child(&bytes, 0x18538067), 0x1f43b675) {
        let base = uint(child(cluster, 0xe7));
        for block in children(cluster, 0xa3) {
            let track = usize::from(block[0] - 0x81);
            let n = counts[track];
            let ms = base + uint(&block[1..3]);
            assert!(ms >= previous);
            previous = ms;
            assert_eq!(ms, [1000 * n, 32 * n, 1000 + 32 * n][track]);
            assert_eq!(block[3], 0x80, "keyframe without lacing");
            let sample = &block[4..];
            match (track, n) {
                (0, _) => {
                    assert_eq!(uint(&sample[..4]), sample.len() - 4);
                    assert_eq!(sample[4], 0x65);
                    assert!(pictures.insert(sample));
                }
                // AAC LC first SCE has a pulse of amplitude 8 on line 7 or 15.
                (1, 0) => assert_eq!(sample, [1, 0x48, 2, 4, 0x81, 0, 0x3c, 1, 0xc0]),
                (2, 0) => assert_eq!(sample, [1, 0x48, 2, 4, 0x81, 0, 0x7c, 1, 0xc0]),
                (1, _) => assert_eq!(sample, [0, 0xc8, 0, 7]),
                (2, _) => assert_eq!(sample, [0, 0xca, 0, 7]),
                _ => panic!("unexpected track"),
            }
            counts[track] += 1;
        }
    }
    assert_eq!(counts, [8, 250, 218]);
}
