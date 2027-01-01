// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read the writer's EBML and four-byte NAL lengths independently.

use super::{hevc_vectors::scenes, sample};
use gms_media::{mkv, video::dynamic::remux_hdr10plus};
use std::io::Cursor;

use super::hevc_vectors;
#[path = "mp4.rs"]
mod input;
#[path = "../../../../xtask/src/bin/fixtures/single_track.rs"]
mod single_track;

fn vint(bytes: &mut &[u8], id: bool) -> usize {
    let width = bytes[0].leading_zeros() as usize + 1;
    assert!((1..=4).contains(&width));
    let (data, rest) = bytes.split_at(width);
    *bytes = rest;
    let value = unsigned(data);
    if id {
        value
    } else {
        value ^ (1 << (width * 7))
    }
}

fn unsigned(bytes: &[u8]) -> usize {
    bytes.iter().fold(0, |acc, &b| (acc << 8) | b as usize)
}

fn fields(mut bytes: &[u8], id: usize) -> Vec<&[u8]> {
    let mut result = Vec::new();
    while !bytes.is_empty() {
        let field = vint(&mut bytes, true);
        let len = vint(&mut bytes, false);
        let (data, rest) = bytes.split_at(len);
        bytes = rest;
        if field == id {
            result.push(data);
        }
    }
    result
}

fn one(bytes: &[u8], id: usize) -> &[u8] {
    let fields = fields(bytes, id);
    assert_eq!(fields.len(), 1);
    fields[0]
}

fn nal<'a>(bytes: &mut &'a [u8]) -> &'a [u8] {
    let length = unsigned(&bytes[..4]);
    let (data, rest) = bytes[4..].split_at(length);
    *bytes = rest;
    data
}

fn find(bytes: &[u8], kind: u8) -> usize {
    bytes
        .windows(6)
        .position(|w| w == [0, 0, 0, 1, kind << 1, 1])
        .unwrap()
}

#[test]
fn remux_keeps_each_hdr10plus_message_with_its_own_idr_and_timestamp() {
    let inputs = scenes();
    let output = remux_hdr10plus(&inputs.each_ref().map(sample)).expect("two HDR10+ scenes");
    let source = input::movie();
    let mut original = Cursor::new(&source);
    let inspection = gms_media::mp4::inspect(&mut original, 32 * 1024).unwrap();
    let track = &inspection.tracks[0];
    assert_eq!(track.profile.as_deref(), Some("Main 10"));
    let remuxed = gms_media::mp4::remux_hdr10plus(&mut original).expect("MP4 to Matroska");
    assert!(
        remuxed == output,
        "output differs from original access units"
    );
    let info = mkv::inspect(&mut Cursor::new(&output), 1 << 20).unwrap();
    assert_eq!(info.duration.unwrap().as_millis(), 80);
    let track = &info.tracks[0];
    assert_eq!(track.codec.as_deref(), Some("V_MPEGH/ISO/HEVC"));
    let video = track.video.as_ref().unwrap();
    assert_eq!((video.width, video.height), (Some(3840), Some(2160)));
    assert_eq!(
        (video.primaries, video.transfer, video.matrix),
        (Some(9), Some(16), Some(9))
    );
    assert_eq!(video.bit_depth, Some(10));
    assert_eq!(video.full_range, Some(false));
    let segment = one(&output, 0x18538067);
    assert_eq!(unsigned(one(one(segment, 0x1549a966), 0x2ad7b1)), 1_000_000);
    let clusters = fields(segment, 0x1f43b675);
    assert_eq!(clusters.len(), 2);
    for (i, cluster) in clusters.iter().enumerate() {
        let time = unsigned(one(cluster, 0xe7));
        assert_eq!(time, i * 40);
        let block = one(cluster, 0xa3);
        assert_eq!(&block[..4], &[0x81, 0, 0, 0x80]);
        let mut bytes = &block[4..];
        let original = &inputs[i].annex_b;
        let idr = find(original, 20);
        let sei = find(original, 39);
        let message = nal(&mut bytes);
        assert_eq!(message, &original[sei + 4..idr]);
        let parsed = gms_media::video::hdr10plus::parse(message).unwrap();
        let max = [999, 4015][i];
        assert_eq!(parsed.average_maxrgb, max);
        assert_eq!(parsed.maxscl, [max; 3]);
        assert!(
            nal(&mut bytes) == &original[idr + 4..],
            "wrong picture at {time} ms"
        );
        assert!(bytes.is_empty());
    }
}

#[test]
fn metadata_must_be_present_valid_and_tied_to_an_independently_decodable_picture() {
    let mut inputs = scenes();
    let pos = find(&inputs[1].annex_b, 39);
    inputs[1].annex_b[pos + 8] ^= 1; // T.35 country code
    assert!(remux_hdr10plus(&inputs.each_ref().map(sample)).is_err());
    let mut inputs = scenes();
    inputs[1] = super::main10();
    inputs[1].pts_ns = 40_000_000;
    assert!(remux_hdr10plus(&inputs.each_ref().map(sample)).is_err());
    let mut inputs = scenes();
    inputs[1].pts_ns += 100;
    assert!(remux_hdr10plus(&inputs.each_ref().map(sample)).is_err());
    let mut inputs = scenes();
    let start = find(&inputs[0].annex_b, 20);
    inputs[0].annex_b.truncate(start + 6);
    assert!(remux_hdr10plus(&inputs.each_ref().map(sample)).is_err());
}

#[test]
fn refused_mp4_metadata_cannot_shift_or_mislabel_the_two_scenes() {
    let source = input::movie();
    for (name, offset) in [
        (b"stts", 15), // presentation clock
        (b"stco", 11), // start of video chunk
        (b"stss", 15), // last sync sample
        (b"stsz", 19), // size of last sample
        (b"stsc", 15), // samples in chunk
        (b"hvcC", 21), // NAL length field width
        (b"colr", 7),  // PQ transfer
        (b"tkhd", 42), // display matrix
        (b"mdhd", 19), // media duration
        (b"url ", 3),  // local data reference
        (b"mdat", 3),  // SEI length
    ] {
        let mut damaged = source.clone();
        let pos = source.windows(4).position(|w| w == name).unwrap() + 4 + offset;
        damaged[pos] ^= 1;
        assert!(
            gms_media::mp4::remux_hdr10plus(&mut Cursor::new(damaged)).is_err(),
            "accepted invalid {name:?}"
        );
    }
}
