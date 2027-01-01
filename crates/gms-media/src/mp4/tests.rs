// SPDX-License-Identifier: AGPL-3.0-or-later

//! Synthetic metadata only. ISO/IEC 14496-12:2026, 14496-15:2024,
//! RFC 6381 §3.3 and Apple QuickTime File Format (2001), chapter lists.

use super::inspect;
use crate::{Chapter, Kind};
use std::io::Cursor;
use std::time::Duration;

fn atom(tag: &[u8; 4], bytes: &[u8]) -> Vec<u8> {
    let len = u32::try_from(bytes.len() + 8).unwrap();
    [&len.to_be_bytes()[..], tag, bytes].concat()
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|x| x.to_be_bytes()).collect()
}

fn movie(tracks: &[Vec<u8>], payload: &[u8]) -> Vec<u8> {
    let mut mvhd = words(&[0, 0, 0, 1000, 2500]);
    mvhd.resize(100, 0);
    [
        atom(b"ftyp", b"isom\0\0\0\0isommp42"),
        atom(b"mdat", payload),
        atom(b"moov", &[atom(b"mvhd", &mvhd), tracks.concat()].concat()),
    ]
    .concat()
}

fn track(id: u32, handler: &[u8; 4], entry: Vec<u8>, tables: Vec<u8>, extra: Vec<u8>) -> Vec<u8> {
    let mut tkhd = words(&[if handler == b"text" { 0 } else { 3 }, 0, 0, id, 0, 2500]);
    tkhd.resize(84, 0);
    let mut hdlr = words(&[0, 0]);
    hdlr.extend(handler);
    hdlr.resize(25, 0);
    let mdhd = if handler == b"soun" {
        words(&[0, 0, 0, 48000, 120000, 0x10b5_0000]) // deu
    } else {
        words(&[0, 0, 0, 1000, 2500, 0x15c7_0000]) // eng
    };
    let stsd = atom(b"stsd", &[words(&[0, 1]), entry].concat());
    let stbl = atom(b"stbl", &[stsd, tables].concat());
    let mdia = atom(
        b"mdia",
        &[
            atom(b"mdhd", &mdhd),
            atom(b"hdlr", &hdlr),
            atom(b"minf", &stbl),
        ]
        .concat(),
    );
    atom(b"trak", &[atom(b"tkhd", &tkhd), extra, mdia].concat())
}

fn visual(tag: &[u8; 4], data: Vec<u8>) -> Vec<u8> {
    let mut header = vec![0; 78];
    header[7] = 1;
    header[24..28].copy_from_slice(&[0x07, 0x80, 0x04, 0x38]);
    atom(tag, &[header, data].concat())
}

#[test]
fn avc_aac_and_referenced_chapter_times() {
    let avc = visual(b"avc1", atom(b"avcC", &[1, 100, 0, 40, 255, 224, 0]));
    let reference = atom(b"tref", &atom(b"chap", &11_u32.to_be_bytes()));
    let video = track(7, b"vide", avc, vec![], reference);
    let esds = atom(
        b"esds",
        &[
            0, 0, 0, 0, 3, 25, 0, 9, 0, 4, 17, 0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 2,
            0x11, 0x90, 6, 1, 2,
        ],
    );
    let mut header = vec![0; 28];
    header[7] = 1;
    let aac = atom(b"mp4a", &[header, esds].concat());
    let audio = track(9, b"soun", aac, vec![], vec![]);
    let tables = [
        atom(b"stts", &words(&[0, 1, 2, 1250])),
        atom(b"stsc", &words(&[0, 1, 1, 2, 1])),
        atom(b"stco", &words(&[0, 1, 32])),
        atom(b"stsz", &words(&[0, 0, 2, 7, 8])),
    ]
    .concat();
    let chapters = track(11, b"text", atom(b"text", &[0; 48]), tables, vec![]);
    let file = movie(&[video, audio, chapters], b"\0\x05First\0\x06Second");
    let result = inspect(&mut Cursor::new(file), 4096).unwrap();

    assert_eq!(result.duration, Some(Duration::from_millis(2500)));
    assert_eq!(result.tracks.len(), 3);
    let video = &result.tracks[0];
    assert_eq!((video.number, video.kind), (7, Kind::Video));
    assert_eq!(video.codec.as_deref(), Some("avc1"));
    assert_eq!(video.profile.as_deref(), Some("High"));
    assert_eq!(video.language.as_deref(), Some("eng"));
    let audio = &result.tracks[1];
    assert_eq!((audio.number, audio.kind), (9, Kind::Audio));
    assert_eq!(audio.codec.as_deref(), Some("mp4a"));
    assert_eq!(audio.profile.as_deref(), Some("AAC LC"));
    assert_eq!(audio.language.as_deref(), Some("deu"));
    assert_eq!(audio.duration, Some(Duration::from_millis(2500)));
    assert_eq!(result.tracks[2].kind, Kind::Other);
    assert_eq!(
        result.chapters,
        [
            Chapter {
                start: Duration::ZERO,
                title: Some("First".into())
            },
            Chapter {
                start: Duration::from_millis(1250),
                title: Some("Second".into())
            }
        ]
    );
}

#[test]
fn hevc_profile_and_hdr_come_from_the_sample_description() {
    let extensions = [
        atom(
            b"hvcC",
            &[
                1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 120, 240, 0, 252, 253, 250, 250, 0, 0, 3, 0,
            ],
        ),
        atom(b"colr", b"nclx\0\x09\0\x10\0\x09\x80"),
        atom(b"clli", &[3, 232, 1, 144]),
        atom(b"mdcv", &[0; 24]),
        atom(
            b"dvvC",
            &[
                1, 0, 16, 5, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
        ),
    ]
    .concat();
    let video = track(1, b"vide", visual(b"hvc1", extensions), vec![], vec![]);
    let result = inspect(&mut Cursor::new(movie(&[video], &[])), 2048).unwrap();
    let track = &result.tracks[0];
    assert_eq!(track.profile.as_deref(), Some("Main 10"));
    assert_eq!(track.enabled, Some(true));
    assert_eq!(track.default, None);
    assert_eq!(
        track.video,
        Some(crate::Video {
            width: Some(1920),
            height: Some(1080),
            bit_depth: Some(10),
            primaries: Some(9),
            transfer: Some(16),
            matrix: Some(9),
            full_range: Some(true),
            max_cll: Some(1000),
            max_fall: Some(400),
            mastering_display: true,
            dolby_vision_profile: Some(8),
        })
    );
}

fn invalid(bytes: &[u8], budget: u64) {
    let error = inspect(&mut Cursor::new(bytes), budget).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn oversized_box_is_rejected_with_just_the_header_budget() {
    invalid(b"\xff\xff\xff\xffmoov", 8);
    invalid(b"\0\0\0\x01moov\xff\xff\xff\xff\xff\xff\xff\xff", 16);
}

#[test]
fn a_box_cannot_extend_past_its_parent_or_have_an_impossible_header_size() {
    invalid(
        &[atom(b"moov", b"\0\0\0\x10free"), atom(b"mdat", b"")].concat(),
        24,
    );
    invalid(b"\0\0\0\x04moov", 8);
    invalid(b"\0\0\0\x01moov\0\0\0\0\0\0\0\x0f", 16);
}

#[test]
fn a_zero_timescale_is_invalid_even_when_duration_is_unknown() {
    invalid(
        &atom(b"moov", &atom(b"mvhd", &words(&[0, 0, 0, 0, u32::MAX]))),
        64,
    );
}

#[test]
fn media_bytes_do_not_consume_the_inspection_budget() {
    let file = movie(&[], &vec![0; 1 << 20]);
    let result = inspect(&mut Cursor::new(&file), 64).unwrap();
    assert_eq!(result.duration, Some(Duration::from_millis(2500)));
    invalid(&file, 31);
}

#[test]
fn sync_samples_use_decode_times_and_offsets_within_chunks() {
    let tables = [
        atom(b"stts", &words(&[0, 2, 2, 500, 2, 750])),
        atom(b"stss", &words(&[0, 2, 2, 4])),
        atom(b"stsc", &words(&[0, 2, 1, 1, 1, 2, 3, 1])),
        atom(b"co64", &words(&[0, 2, 0, 32, 0, 40])),
        atom(b"stsz", &words(&[0, 0, 4, 5, 10, 9, 7])),
    ]
    .concat();
    let video = track(42, b"vide", visual(b"avc1", vec![]), tables, vec![]);
    let result = inspect(&mut Cursor::new(movie(&[video], &[0; 34])), 1024).unwrap();
    assert_eq!(
        result.seek_points,
        [
            crate::SeekPoint {
                track: 42,
                time: Duration::from_millis(500),
                offset: 40
            },
            crate::SeekPoint {
                track: 42,
                time: Duration::from_millis(1750),
                offset: 59
            },
        ]
    );
}

#[test]
fn nero_chpl_v1_uses_units_of_one_hundred_nanoseconds() {
    let mut list = vec![1, 0, 0, 0, 0, 0, 0, 0, 1];
    list.extend(15_000_001_u64.to_be_bytes());
    list.extend(b"\x05Scene");
    let file = movie(&[atom(b"udta", &atom(b"chpl", &list))], &[]);
    let result = inspect(&mut Cursor::new(file), 512).unwrap();
    assert_eq!(
        result.chapters,
        [Chapter {
            start: Duration::new(1, 500_000_100),
            title: Some("Scene".into())
        }]
    );
}

#[test]
fn forced_subtitles_are_distinct_from_enabled_and_default() {
    let mut tx3g = vec![0; 38];
    tx3g[8] = 0xc0;
    let subtitle = track(5, b"sbtl", atom(b"tx3g", &tx3g), vec![], vec![]);
    let result = inspect(&mut Cursor::new(movie(&[subtitle], &[])), 1024).unwrap();
    assert_eq!(result.tracks[0].kind, Kind::Subtitle);
    assert_eq!(result.tracks[0].forced, Some(true));
    assert_eq!(result.tracks[0].default, None);
}

#[test]
fn version_one_duration_and_missing_duration_stay_distinct() {
    let header = |high, low| {
        atom(
            b"moov",
            &atom(b"mvhd", &words(&[1 << 24, 0, 0, 0, 0, 2, high, low])),
        )
    };
    for (bytes, duration) in [
        (
            header(1, 1),
            Some(Duration::new(2_147_483_648, 500_000_000)),
        ),
        (header(u32::MAX, u32::MAX), None),
    ] {
        assert_eq!(
            inspect(&mut Cursor::new(bytes), 64).unwrap().duration,
            duration
        );
    }
}

#[test]
fn size_zero_means_eof_even_in_a_nested_box() {
    invalid(
        &[atom(b"moov", b"\0\0\0\0free"), atom(b"mdat", &[])].concat(),
        24,
    );
    let extended = b"\0\0\0\x01moov\0\0\0\0\0\0\0\x10\0\0\0\0mdatdata";
    assert!(inspect(&mut Cursor::new(extended), 24).is_ok());
}

#[test]
fn implicit_sync_tables_stay_sparse_for_long_audio() {
    let count = 65_537_u32;
    let offsets = [
        words(&[0, count]),
        (32..32 + count).flat_map(u32::to_be_bytes).collect(),
    ]
    .concat();
    let tables = [
        atom(b"stts", &words(&[0, 1, count, 1024])),
        atom(b"stsc", &words(&[0, 1, 1, 1, 1])),
        atom(b"stco", &offsets),
        atom(b"stsz", &words(&[0, 1, count])),
    ]
    .concat();
    let audio = track(9, b"soun", atom(b"mp4a", &[0; 28]), tables, vec![]);
    let file = movie(&[audio], &vec![0; count as usize]);
    let result = inspect(&mut Cursor::new(file), 300_000).unwrap();
    assert_eq!(result.tracks[0].profile, None);
    assert!(result.seek_points.len() < count as usize);
    assert_eq!(result.seek_points[0].offset, 32);
    assert_eq!(result.seek_points.last().unwrap().offset, 65_568);
}

#[test]
fn text_handler_can_carry_a_timed_text_subtitle() {
    let subtitles = track(5, b"text", atom(b"tx3g", &[0; 38]), vec![], vec![]);
    let result = inspect(&mut Cursor::new(movie(&[subtitles], &[])), 512).unwrap();
    assert_eq!(result.tracks[0].kind, Kind::Subtitle);
    assert_eq!(result.tracks[0].enabled, Some(false));
}

#[test]
fn out_of_range_sample_description_indices_are_rejected() {
    let tables = [
        atom(b"stts", &words(&[0, 1, 1, 2500])),
        atom(b"stsc", &words(&[0, 1, 1, 1, 2])),
        atom(b"stco", &words(&[0, 1, 32])),
        atom(b"stsz", &words(&[0, 3, 1])),
    ]
    .concat();
    let video = track(8, b"vide", visual(b"avc1", vec![]), tables, vec![]);
    invalid(&movie(&[video], &[0; 3]), 1024);
}

#[test]
fn the_description_table_must_not_hide_more_entries_than_declared() {
    let entries = [visual(b"avc1", vec![]), visual(b"hvc1", vec![])].concat();
    let video = track(7, b"vide", entries, vec![], vec![]);
    invalid(&movie(&[video], &[]), 1024);
}

#[test]
fn unknown_language_and_missing_profile_are_not_defaults() {
    let header = atom(b"tkhd", &words(&[3, 0, 0, 1]));
    let timing = atom(b"mdhd", &words(&[0, 0, 0, 1000, u32::MAX, 0x55c4_0000]));
    let language = atom(b"elng", b"\0\0\0\0und\0");
    let media = atom(b"mdia", &[timing, language].concat());
    let file = movie(&[atom(b"trak", &[header, media].concat())], &[]);
    let result = inspect(&mut Cursor::new(file), 256).unwrap();
    let track = &result.tracks[0];
    assert_eq!(track.language, None);
    assert_eq!(track.kind, Kind::Other);
    assert_eq!(track.codec, None);
    assert_eq!(track.profile, None);
    assert_eq!(track.duration, None);
}
