// SPDX-License-Identifier: AGPL-3.0-or-later

//! #63. Compare selected Matroska and ISO BMFF payloads independent of the GMS readers.
//! Matroska SimpleBlock (RFC 9559 §10) and fragmented MP4 (RFC 8216 §3.3).

use gms_media::remux::Remux;
use std::{fs, io::Cursor, process::Command};

fn fixture(binary: &str, name: &str) -> Vec<u8> {
    let path = std::env::temp_dir().join(format!("gms-remux-{name}-{}.mkv", std::process::id()));
    let output = Command::new(binary).arg(&path).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    bytes
}

#[test]
fn half_hour_episode_can_seek_and_replay_the_last_fragment() {
    let data = fixture(env!("CARGO_BIN_EXE_long_episode"), "episode");
    let mut movie = Remux::open(Cursor::new(&data), 1, 2, 960_000_000_000).unwrap();
    assert_eq!(movie.segments().len(), 240);
    assert_eq!(movie.segments()[0].start_ns, 960_000_000_000);
    let last = movie.fragment(239).unwrap();
    assert_ne!(last, movie.fragment(0).unwrap());
    assert_eq!(movie.fragment(239).unwrap(), last);
    assert!(movie.fragment(240).is_err());
    assert!(Remux::open(Cursor::new(&data), 1, 2, 1_920_000_000_000).is_err());
}

#[path = "support/ebml.rs"]
mod ebml;
use ebml::{child, children, uint};

#[derive(Debug, PartialEq, Eq)]
struct Packet {
    // All fixture timestamps are exact in milliseconds and both BMFF media clocks.
    ms: u64,
    payload: Vec<u8>,
}

fn original(bytes: &[u8], track: u8) -> Vec<Packet> {
    let mut packets = vec![];
    for cluster in children(child(bytes, 0x18538067), 0x1f43b675) {
        let start = uint(child(cluster, 0xe7));
        for block in children(cluster, 0xa3) {
            if block[0] == 0x80 | track {
                assert_eq!(block[3], 0x80);
                packets.push(Packet {
                    ms: (start + uint(&block[1..3])) as u64,
                    payload: block[4..].to_vec(),
                });
            }
        }
    }
    packets
}

fn take<'a>(input: &mut &'a [u8], kind: &[u8; 4]) -> &'a [u8] {
    assert_eq!(&input[4..8], kind);
    let len = uint(&input[..4]);
    &input.split_off(..len).unwrap()[8..]
}

// Resolve run offsets from moof, independently of the writer. Every byte of
// mdat must belong to exactly one access unit in the declared order.
fn collect(data: &[u8], output: &mut [Vec<Packet>; 2]) {
    let mut stream = data;
    take(&mut stream, b"styp");
    let base = stream;
    let mut movie = take(&mut stream, b"moof");
    take(&mut movie, b"mfhd");
    let mut offset = base.len() - stream.len() + 8;
    let mut media = take(&mut stream, b"mdat");
    assert!(stream.is_empty());
    for (i, track) in output.iter_mut().enumerate() {
        let mut traf = take(&mut movie, b"traf");
        let tfhd = take(&mut traf, b"tfhd");
        assert_eq!(uint(&tfhd[..4]), 0x020000);
        assert_eq!(uint(&tfhd[4..]), i + 1);
        let tfdt = take(&mut traf, b"tfdt");
        assert_eq!(tfdt[0], 1);
        let mut time = uint(&tfdt[4..]);
        let run = take(&mut traf, b"trun");
        assert!(traf.is_empty());
        assert_eq!(uint(&run[..4]), 0x701);
        assert_eq!(uint(&run[8..12]), offset);
        assert_eq!(run.len(), 12 + 12 * uint(&run[4..8]));
        let rate = [90, 32][i];
        for row in run[12..].as_chunks::<12>().0 {
            let size = uint(&row[4..8]);
            assert_eq!(time % rate, 0);
            track.push(Packet {
                ms: (time / rate) as u64,
                payload: media.split_off(..size).unwrap().to_vec(),
            });
            assert_eq!(uint(&row[8..]), 0x0200_0000);
            time += uint(&row[..4]);
            offset += size;
        }
    }
    assert!(media.is_empty() && movie.is_empty());
}

fn converted(file: &[u8], audio: u64, start: u64) -> [Vec<Packet>; 2] {
    let mut movie = Remux::open(Cursor::new(file), 1, audio, start).unwrap();
    let mut init = movie.init();
    take(&mut init, b"ftyp");
    let moov = take(&mut init, b"moov");
    assert!(init.is_empty());
    assert!(moov.windows(4).any(|tag| tag == b"avcC"));
    assert!(moov.windows(4).any(|tag| tag == b"esds"));
    let mut packets = [Vec::new(), Vec::new()];
    assert_eq!(movie.segments().len(), if start == 0 { 2 } else { 1 });
    for i in 0..movie.segments().len() {
        assert_eq!(movie.segments()[i].duration_ns, 4_000_000_000);
        collect(&movie.fragment(i).unwrap(), &mut packets);
    }
    packets
}

#[test]
fn second_soundtrack_retains_its_pulse_and_exact_one_second_delay() {
    let data = fixture(env!("CARGO_BIN_EXE_remux_fixture"), "pulses");
    let video = original(&data, 1);
    let first = original(&data, 2);
    let second = original(&data, 3);
    assert_eq!([video.len(), first.len(), second.len()], [8, 250, 218]);
    assert_ne!(first[0].payload, second[0].payload);
    let [picture, sound] = converted(&data, 3, 0);
    assert_eq!(sound[0].ms - picture[0].ms, 1000);
    assert_eq!(picture, video);
    assert_eq!(sound, second);
    let [other_picture, other_sound] = converted(&data, 2, 0);
    assert_eq!(other_picture, video);
    assert_eq!(other_sound, first);
    assert_ne!(other_sound[0], sound[0]);

    let [resumed, late] = converted(&data, 3, 4_000_000_000);
    assert_eq!(resumed, video[4..]);
    assert_eq!(late[0].ms, 3976);
    assert_eq!(late, second[93..]);
}

#[test]
fn an_incompatible_selected_track_fails_before_initialization() {
    let mut data = fixture(env!("CARGO_BIN_EXE_remux_fixture"), "unsupported");
    let offset = data.windows(5).rposition(|tag| tag == b"A_AAC").unwrap();
    data[offset..offset + 5].copy_from_slice(b"A_AC3");
    let Err(err) = Remux::open(Cursor::new(&data), 1, 3, 0) else {
        panic!("offered a remux of an incompatible track");
    };
    assert!(err.to_string().contains("track 3"), "{err}");
    // An unsupported alternative must not affect the compatible selection.
    assert_eq!(converted(&data, 2, 0)[1], original(&data, 2));
}
