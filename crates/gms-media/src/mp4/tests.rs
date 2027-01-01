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

// ISO/IEC 14496-3:2019, subparts 1 and 4. The MP4 sample entry and
// media timescale deliberately indicate stereo and 48 kHz regardless of ASC.
fn aac_movie(config: &[u8]) -> Vec<u8> {
    let len = u8::try_from(config.len()).unwrap();
    let mut esds = vec![0; 4];
    esds.extend([3, 23 + len, 0, 9, 0]); // ES_Descriptor
    esds.extend([4, 15 + len, 0x40, 0x15]); // MPEG-4 audio
    esds.extend([0; 11]); // buffer size and bitrates
    esds.extend([5, len]); // DecoderSpecificInfo
    esds.extend(config);
    esds.extend([6, 1, 2]);
    let mut entry = words(&[0, 1, 0, 0, 2 << 16 | 16, 0, 48_000 << 16]);
    entry.extend(atom(b"esds", &esds));
    let audio = track(9, b"soun", atom(b"mp4a", &entry), vec![], vec![]);
    movie(&[audio], &[])
}

#[test]
fn aac_properties_come_from_audio_specific_config() {
    for (config, channels, sample_rate) in [
        (&[0x12, 0x88][..], 1, 32_000),
        (&[0x11, 0xb0], 6, 48_000), // RFC 3640 §3.3.6
        (&[0x12, 0x38], 8, 44_100),
        (&[0x17, 0x80, 0x3e, 0x80, 0x08], 1, 32_000), // explicit frequency
        (&[0x12, 0x88, 0x56, 0xe5, 0x00], 1, 32_000), // no SBR
    ] {
        let result = inspect(&mut Cursor::new(aac_movie(config)), 512).unwrap();
        let track = &result.tracks[0];
        assert_eq!(track.profile.as_deref(), Some("AAC LC"));
        assert_eq!(
            track.audio,
            Some(crate::Audio {
                channels: Some(channels),
                sample_rate: Some(sample_rate),
            })
        );
    }
}

#[test]
fn aac_configuration_must_fit_the_decoder_specific_descriptor() {
    for config in [
        &[0x12][..],
        &[0x17, 0x80, 0x3e, 0x80],
        &[0x2b, 0x92],
        &[0x13, 0x10, 0x56, 0xe5],
    ] {
        invalid(&aac_movie(config), 512);
    }
}

#[test]
fn aac_does_not_infer_unknown_parameters_from_the_sample_entry() {
    for (config, channels, sample_rate) in [
        ([0x12, 0x00], None, Some(44_100)), // channels depend on a program config element
        ([0x16, 0x90], Some(2), None),      // reserved frequency index
    ] {
        let result = inspect(&mut Cursor::new(aac_movie(&config)), 512).unwrap();
        assert_eq!(
            result.tracks[0].audio,
            Some(crate::Audio {
                channels,
                sample_rate,
            })
        );
    }
    let unknown = inspect(&mut Cursor::new(aac_movie(&[0x41, 0x90])), 512).unwrap();
    assert_eq!(unknown.tracks[0].audio, None);
}

#[test]
fn aac_extensions_distinguish_output_from_the_core_rate_and_channels() {
    // ISO/IEC 14496-3:2019. A 24 kHz core, explicit 48 kHz SBR.
    for (config, profile) in [
        (&[0x2b, 0x11, 0x88, 0][..], "HE-AAC"),
        (&[0xeb, 0x09, 0x88, 0], "HE-AAC v2"),
        (&[0x13, 0x10, 0x56, 0xe5, 0x98], "HE-AAC"),
        (&[0x13, 0x08, 0x56, 0xe5, 0x9d, 0x48, 0x80], "HE-AAC v2"),
    ] {
        let result = inspect(&mut Cursor::new(aac_movie(config)), 512).unwrap();
        assert_eq!(result.tracks[0].profile.as_deref(), Some(profile));
        assert_eq!(
            result.tracks[0].audio,
            Some(crate::Audio {
                channels: Some(2),
                sample_rate: Some(48_000),
            })
        );
    }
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
fn webvtt_with_a_text_handler_is_a_subtitle() {
    let subtitle = track(5, b"text", atom(b"wvtt", &[0; 8]), vec![], vec![]);
    let result = inspect(&mut Cursor::new(movie(&[subtitle], &[])), 512).unwrap();
    assert_eq!(result.tracks[0].kind, Kind::Subtitle);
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

// ISO/IEC 14496-12:2015 §8.7.3.3. The first nibble is the first sample.
fn compact_movie(width: u32, count: u32, entries: &[u8], extra: Vec<u8>) -> Vec<u8> {
    let sizes = [words(&[0, width, count]), entries.to_vec()].concat();
    let tables = [
        atom(b"stts", &words(&[0, 1, 3, 500])),
        atom(b"stss", &words(&[0, 2, 2, 3])),
        atom(b"stsc", &words(&[0, 1, 1, 3, 1])),
        atom(b"stco", &words(&[0, 1, 32])),
        atom(b"stz2", &sizes),
        extra,
    ]
    .concat();
    let video = track(7, b"vide", visual(b"avc1", vec![]), tables, vec![]);
    movie(&[video], &[0; 1324])
}

#[test]
fn compact_sizes_locate_sync_samples_at_all_three_widths() {
    for (width, entries, second, third) in [
        (4, &[0x39, 0x20][..], 35, 44),
        (8, &[200, 22, 3], 232, 254),
        (16, &[1, 35, 4, 5, 0, 4], 323, 1352),
    ] {
        let file = compact_movie(width, 3, entries, vec![]);
        let result = inspect(&mut Cursor::new(file), 512).unwrap();
        assert_eq!(
            result.seek_points,
            [
                crate::SeekPoint {
                    track: 7,
                    time: Duration::from_millis(500),
                    offset: second
                },
                crate::SeekPoint {
                    track: 7,
                    time: Duration::from_secs(1),
                    offset: third
                },
            ],
            "width {width}"
        );
    }
}

#[test]
fn compact_sizes_require_exact_length_width_and_zero_padding() {
    for (width, count, entries) in [
        (12, 3, &[0; 5][..]),
        (4, 3, &[0x39, 0x2f]),
        (8, 3, &[0; 2]),
        (16, 3, &[0; 7]),
        (8, u32::MAX, &[]),
    ] {
        invalid(&compact_movie(width, count, entries, vec![]), 512);
    }
    let duplicate = atom(b"stsz", &words(&[0, 1, 3]));
    invalid(&compact_movie(4, 3, &[0x39, 0x20], duplicate), 512);
}

// ISO/IEC 14496-12:2015 §§8.8.8–8.8.11. The moof header starts at byte 429.
// The audio track uses 48 kHz and has two runs of three and two samples.
fn fragmented(index: &[u8]) -> Vec<u8> {
    let audio = track(9, b"soun", atom(b"mp4a", &[0; 28]), vec![], vec![]);
    let extends = atom(b"mvex", &atom(b"trex", &words(&[0, 9, 1, 1024, 1, 0])));
    let mut file = movie(&[audio, extends], &[]);
    assert_eq!(file.len(), 429);
    let traf = atom(
        b"traf",
        &[
            atom(b"tfhd", &words(&[0x020000, 9])),
            atom(b"trun", &words(&[1, 3, 92])),
            atom(b"trun", &words(&[0, 2])),
        ]
        .concat(),
    );
    file.extend(atom(
        b"moof",
        &[atom(b"mfhd", &words(&[0, 1])), traf].concat(),
    ));
    file.extend(atom(b"mdat", &[0; 5]));
    file.extend(index);
    file
}

fn random_access(tables: &[u8]) -> Vec<u8> {
    let size = u32::try_from(24 + tables.len()).unwrap();
    let footer = atom(b"mfro", &words(&[0, size]));
    atom(b"mfra", &[tables, &footer].concat())
}

#[test]
fn fragment_index_uses_track_presentation_ticks_and_points_to_the_moof() {
    // v0 uses one byte per number. v1 uses two, three and four bytes respectively.
    for (header, numbers, expected) in [
        (
            words(&[0, 9, 0, 1, 60_000, 429]),
            &[1, 1, 1][..],
            Duration::from_millis(1250),
        ),
        (
            words(&[1 << 24, 9, 0b01_10_11, 1, 1, 25_032_704, 0, 429]),
            &[0, 1, 0, 0, 2, 0, 0, 0, 2],
            Duration::from_secs(90_000),
        ),
    ] {
        let tfra = atom(b"tfra", &[header.as_slice(), numbers].concat());
        let file = fragmented(&random_access(&tfra));
        let result = inspect(&mut Cursor::new(file), 512).unwrap();
        assert_eq!(
            result.seek_points,
            [crate::SeekPoint {
                track: 9,
                time: expected,
                offset: 429
            }]
        );
    }
}

#[test]
fn fragments_only_get_seek_points_for_listed_entries() {
    let empty = atom(b"tfra", &words(&[0, 9, 0, 0]));
    let one = atom(
        b"tfra",
        &[words(&[0, 9, 0, 1, 0, 429]), vec![1, 1, 1]].concat(),
    );
    for (index, count) in [
        (vec![], 0),
        (random_access(&[]), 0),
        (random_access(&empty), 0),
        (random_access(&one), 1),
    ] {
        let result = inspect(&mut Cursor::new(fragmented(&index)), 512).unwrap();
        assert_eq!(result.seek_points.len(), count);
        assert_eq!(result.tracks[0].number, 9);
    }
}

#[test]
fn fragment_index_targets_must_exist_in_the_matching_track_run() {
    for (track_id, offset, numbers) in [
        (99, 429, [1, 1, 1]),
        (9, 430, [1, 1, 1]),
        (9, 429, [0, 1, 1]),
        (9, 429, [2, 1, 1]),
        (9, 429, [1, 3, 1]),
        (9, 429, [1, 1, 0]),
        (9, 429, [1, 2, 3]),
    ] {
        let table = atom(
            b"tfra",
            &[words(&[0, track_id, 0, 1, 0, offset]), numbers.to_vec()].concat(),
        );
        invalid(&fragmented(&random_access(&table)), 512);
    }
}

#[test]
fn fragment_indexes_reject_invalid_widths_counts_and_footers() {
    for fields in [
        words(&[2 << 24, 9, 0, 0]),
        words(&[0, 9, 64, 0]),
        words(&[0, 9, 0, u32::MAX]),
        words(&[0, 9, 0, 1, 0, 429]),
        words(&[0, 9, 0, 0, 0]),
    ] {
        invalid(&fragmented(&random_access(&atom(b"tfra", &fields))), 512);
    }
    let empty = atom(b"tfra", &words(&[0, 9, 0, 0]));
    invalid(&fragmented(&random_access(&empty.repeat(2))), 512);
    invalid(&fragmented(&atom(b"mfra", &empty)), 512);
    invalid(
        &fragmented(&atom(b"mfra", &atom(b"mfro", &words(&[0, 25])))),
        512,
    );
}
