// SPDX-License-Identifier: AGPL-3.0-or-later

//! #39. Synthetic Matroska v4 metadata based on RFC 9559 §5.1 and RFC 8794 §§4–7.

use super::inspect;
use crate::{Audio, Chapter, Inspection, Kind, SeekPoint, Video};
use std::io::{self, Cursor, ErrorKind};
use std::time::Duration;

fn element(id: u32, payload: impl AsRef<[u8]>) -> Vec<u8> {
    let payload = payload.as_ref();
    let mut bytes = id
        .to_be_bytes()
        .into_iter()
        .skip_while(|&b| b == 0)
        .collect::<Vec<_>>();
    let size = u32::try_from(payload.len()).unwrap();
    assert!(size < 0x0fff_ffff);
    bytes.extend((size | 0x1000_0000).to_be_bytes());
    bytes.extend(payload);
    bytes
}

fn document(body: Vec<u8>) -> Vec<u8> {
    let header = [
        element(0x4282, b"matroska"),
        element(0x4287, [4]),
        element(0x4285, [2]),
    ]
    .concat();
    [element(0x1a45dfa3, header), element(0x18538067, body)].concat()
}

fn info(extra: Vec<u8>) -> Vec<u8> {
    element(
        0x1549a966,
        [element(0x4d80, b"GMS"), element(0x5741, b"GMS"), extra].concat(),
    )
}

fn entry(number: u8, kind: u8, codec: &str, extra: Vec<u8>) -> Vec<u8> {
    element(
        0xae,
        [
            element(0xd7, [number]),
            element(0x73c5, [number]),
            element(0x83, [kind]),
            element(0x86, codec),
            extra,
        ]
        .concat(),
    )
}

fn parse(file: &[u8]) -> io::Result<Inspection> {
    inspect(&mut Cursor::new(file), file.len() as u64)
}

#[test]
fn distinguishes_german_and_original_audio_and_only_the_forced_subtitle() {
    let tracks = element(
        0x1654ae6b,
        [
            entry(
                2,
                2,
                "A_AC3",
                [
                    element(0x22b59d, "de-CH"),
                    element(0x22b59c, "ger"),
                    element(0xe1, []),
                ]
                .concat(),
            ),
            entry(
                5,
                2,
                "A_AC3",
                [
                    element(0x536e, "Original"),
                    element(0x55ae, [1]),
                    element(0x88, [0]),
                    element(0xe1, []),
                ]
                .concat(),
            ),
            entry(7, 17, "S_TEXT/UTF8", element(0x22b59c, "ger")),
            entry(
                8,
                17,
                "S_TEXT/UTF8",
                [element(0x22b59c, "ger"), element(0x55aa, [1])].concat(),
            ),
        ]
        .concat(),
    );
    let file = document([info(vec![]), tracks].concat());
    let observed = parse(&file).unwrap().tracks;
    let summary: Vec<_> = observed
        .iter()
        .map(|t| (t.number, t.kind, t.language.as_deref(), t.default, t.forced))
        .collect();
    assert_eq!(
        summary,
        [
            (2, Kind::Audio, Some("de-CH"), Some(true), Some(false)),
            (5, Kind::Audio, Some("eng"), Some(false), Some(false)),
            (7, Kind::Subtitle, Some("ger"), Some(true), Some(false)),
            (8, Kind::Subtitle, Some("ger"), Some(true), Some(true)),
        ]
    );
    assert_eq!(observed[1].name.as_deref(), Some("Original"));
    assert_eq!(observed[1].original, Some(true));
    assert_eq!(observed[0].original, None);
    assert_eq!(observed[0].enabled, Some(true));
    assert_eq!(observed[1].codec.as_deref(), Some("A_AC3"));
    assert_eq!(observed[3].codec.as_deref(), Some("S_TEXT/UTF8"));
}

fn audio() -> Vec<u8> {
    element(0x1654ae6b, entry(1, 2, "A_AC3", element(0xe1, [])))
}

// RFC 9559 §5.1.4.1.29.2, Table 19. SBR's output rate takes precedence
// regardless of element order. Without SBR, use the track sampling rate.
#[test]
fn reads_channels_and_output_rate_per_audio_track() {
    let surround = element(
        0xe1,
        [element(0x9f, [6]), element(0xb5, 48_000f32.to_be_bytes())].concat(),
    );
    let sbr = element(
        0xe1,
        [
            element(0x78b5, 44_100f64.to_be_bytes()),
            element(0xb5, 22_050f32.to_be_bytes()),
            element(0x9f, [2]),
        ]
        .concat(),
    );
    let tracks = element(
        0x1654ae6b,
        [entry(1, 2, "A_AC3", surround), entry(2, 2, "A_AAC", sbr)].concat(),
    );
    let tracks = parse(&document([info(vec![]), tracks].concat()))
        .unwrap()
        .tracks;
    assert_eq!(
        tracks[0].audio,
        Some(Audio {
            channels: Some(6),
            sample_rate: Some(48_000),
        })
    );
    assert_eq!(
        tracks[1].audio,
        Some(Audio {
            channels: Some(2),
            sample_rate: Some(44_100),
        })
    );
}

// RFC 8794 §11.1.19. Mandatory defaults require the parent Audio element.
#[test]
fn audio_defaults_apply_only_within_the_audio_element() {
    let tracks = element(
        0x1654ae6b,
        [
            entry(1, 2, "A_PCM/INT/LIT", element(0xe1, [])),
            entry(2, 2, "A_AC3", vec![]),
            entry(3, 17, "S_TEXT/UTF8", element(0xe1, [])),
        ]
        .concat(),
    );
    let tracks = parse(&document([info(vec![]), tracks].concat()))
        .unwrap()
        .tracks;
    assert_eq!(
        tracks[0].audio,
        Some(Audio {
            channels: Some(1),
            sample_rate: Some(8_000),
        })
    );
    assert_eq!(tracks[1].audio, None);
    assert_eq!(tracks[2].audio, None);
}

#[test]
fn no_cues_preserves_tracks_without_inventing_seek_points() {
    // One silent 16-bit mono PCM sample. Its cluster timestamp is not a cue.
    let pcm = element(
        0xe1,
        [
            element(0xb5, 48_000f32.to_be_bytes()),
            element(0x9f, [1]),
            element(0x6264, [16]),
        ]
        .concat(),
    );
    let tracks = element(0x1654ae6b, entry(1, 2, "A_PCM/INT/LIT", pcm));
    let cluster = element(
        0x1f43b675,
        [element(0xe7, [0]), element(0xa3, [0x81, 0, 0, 0x80, 0, 0])].concat(),
    );
    let file = document([info(vec![]), tracks, cluster].concat());
    let parsed = parse(&file).unwrap();
    assert_eq!(parsed.tracks.len(), 1);
    assert_eq!(parsed.tracks[0].number, 1);
    assert_eq!(parsed.tracks[0].codec.as_deref(), Some("A_PCM/INT/LIT"));
    assert!(parsed.seek_points.is_empty());
    assert_eq!(parsed.duration, None);
}

#[test]
fn rejects_truncated_element_then_reads_a_valid_file() {
    let file = document([info(vec![]), audio()].concat());
    let err = parse(&file[..file.len() - 1]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidData);
    assert_eq!(parse(&file).unwrap().tracks.len(), 1);
}

fn invalid(bytes: &[u8]) {
    assert_eq!(parse(bytes).unwrap_err().kind(), ErrorKind::InvalidData);
}

fn with_audio_fields(fields: Vec<u8>) -> Vec<u8> {
    let tracks = element(0x1654ae6b, entry(1, 2, "A_AAC", element(0xe1, fields)));
    document([info(vec![]), tracks].concat())
}

// RFC 8794 §11.1.6.8 requires readers to interpret mandatory empty
// elements using their defaults, distinct from an explicitly stored zero.
#[test]
fn empty_mandatory_audio_fields_are_distinct_from_zero_values() {
    let file = with_audio_fields([element(0x9f, []), element(0xb5, [])].concat());
    assert_eq!(
        parse(&file).unwrap().tracks[0].audio,
        Some(Audio {
            channels: Some(1),
            sample_rate: Some(8_000),
        })
    );
    invalid(&with_audio_fields(element(0x78b5, [])));
}

#[test]
fn rejects_zero_overflowing_and_duplicate_audio_channels() {
    for fields in [
        element(0x9f, [0]),
        element(0x9f, (1_u64 << 32).to_be_bytes()),
        [element(0x9f, [2]), element(0x9f, [6])].concat(),
    ] {
        invalid(&with_audio_fields(fields));
    }
}

#[test]
fn rejects_malformed_audio_frequencies_even_when_an_output_rate_is_present() {
    for id in [0xb5, 0x78b5] {
        let other = if id == 0xb5 { 0x78b5 } else { 0xb5 };
        for field in [
            element(id, 0f32.to_be_bytes()),
            element(id, (-1f64).to_be_bytes()),
            element(id, f32::INFINITY.to_be_bytes()),
            element(id, f64::NAN.to_be_bytes()),
            element(id, 4_294_967_296f64.to_be_bytes()),
            element(id, [0; 3]),
            [
                element(id, 8_000f32.to_be_bytes()),
                element(id, 16_000f32.to_be_bytes()),
            ]
            .concat(),
        ] {
            invalid(&with_audio_fields(
                [element(other, 48_000f32.to_be_bytes()), field].concat(),
            ));
        }
    }
}

#[test]
fn fractional_output_rate_is_neither_rounded_nor_replaced_by_the_input_rate() {
    let file = with_audio_fields(
        [
            element(0xb5, 22_050f32.to_be_bytes()),
            element(0x78b5, 44_100.5f64.to_be_bytes()),
            element(0x9f, [2]),
        ]
        .concat(),
    );
    assert_eq!(
        parse(&file).unwrap().tracks[0].audio,
        Some(Audio {
            channels: Some(2),
            sample_rate: None,
        })
    );
}

#[test]
fn rejects_invalid_vints_and_children_that_cross_their_parent() {
    for broken in [
        vec![0],
        vec![0xae, 0xff],
        vec![0xff, 0x80],
        vec![0x40, 0x01, 0x80],
        vec![0xae, 0x82, 0x86, 0x81],
        vec![0xae, 0x81, 0xd7],
    ] {
        invalid(&document(
            [info(vec![]), element(0x1654ae6b, broken), audio()].concat(),
        ));
    }
}

#[test]
fn rejects_invalid_track_data_instead_of_returning_defaults() {
    for bad_field in [
        element(0x22b59d, "de\n"),
        element(0x22b59c, "français"),
        element(0xd7, [5]),
        element(0x86, "A_FLAC"),
        [element(0xe1, []), element(0xe1, [])].concat(),
        [element(0x88, [1]), element(0x88, [0])].concat(),
        element(0x88, [2]),
        element(0x55aa, [0; 9]),
        element(0x536e, [0xff]),
        element(0x536e, [b'a'; 5000]),
    ] {
        invalid(&document(
            [
                info(vec![]),
                element(0x1654ae6b, entry(1, 2, "A_AC3", bad_field)),
            ]
            .concat(),
        ));
    }
    let track = entry(1, 2, "A_AC3", vec![]);
    for entry in [
        entry(0, 2, "A_AC3", vec![]),
        [track.clone(), track].concat(),
        element(0xae, []),
    ] {
        invalid(&document(
            [info(vec![]), element(0x1654ae6b, entry)].concat(),
        ));
    }
}

#[test]
fn enforces_read_budget_and_skips_large_unrequested_data() {
    let file = document([info(vec![]), element(0xec, vec![0; 1_000_000]), audio()].concat());
    let mut input = Cursor::new(&file);
    assert!(inspect(&mut input, 10).is_err());
    assert!(input.position() <= 10);
    assert_eq!(inspect(&mut input, 256).unwrap().tracks.len(), 1);
}

#[test]
fn bounds_work_even_with_an_unlimited_read_budget() {
    let file = document([info(vec![]), audio(), [0xec, 0x80].repeat(300_000)].concat());
    assert!(inspect(&mut Cursor::new(file), u64::MAX).is_err());
}

#[test]
fn checks_document_type_and_ebml_limits() {
    let segment = element(0x18538067, [info(vec![]), audio()].concat());
    for bad in [
        element(0x4282, "webm"),
        [element(0x4282, "matroska"), element(0x42f2, [8])].concat(),
        [element(0x4282, "matroska"), element(0x42f3, [1])].concat(),
        [element(0x4282, "matroska"), element(0x42f7, [2])].concat(),
        [element(0x4282, "matroska"), element(0x4285, [5])].concat(),
        [element(0x4282, "webm"), element(0x4282, "matroska")].concat(),
    ] {
        invalid(&[element(0x1a45dfa3, bad), segment.clone()].concat());
    }
}

#[test]
fn duration_uses_segment_ticks_in_either_field_order() {
    let custom = info(
        [
            element(0x4489, 125.5f64.to_be_bytes()),
            element(0x2ad7b1, 2_000_000u32.to_be_bytes()),
        ]
        .concat(),
    );
    let file = document([custom, audio()].concat());
    assert_eq!(
        parse(&file).unwrap().duration,
        Some(Duration::from_millis(251))
    );
    let file = document([info(element(0x4489, 1.5f32.to_be_bytes())), audio()].concat());
    assert_eq!(
        parse(&file).unwrap().duration,
        Some(Duration::from_micros(1500))
    );
}

#[test]
fn rejects_bad_timebases_and_nonpositive_or_overflowing_durations() {
    for timing in [
        element(0x2ad7b1, [0]),
        element(0x4489, f64::NAN.to_be_bytes()),
        element(0x4489, f64::MAX.to_be_bytes()),
        element(0x4489, (-1f32).to_be_bytes()),
        element(0x4489, 0f64.to_be_bytes()),
        element(0x4489, [0; 7]),
    ] {
        invalid(&document([info(timing), audio()].concat()));
    }
}

fn video(extra: Vec<u8>) -> Vec<u8> {
    let tracks = element(0x1654ae6b, entry(1, 1, "V_MPEGH/ISO/HEVC", extra));
    document([info(vec![]), tracks].concat())
}

#[test]
fn reads_colour_and_dolby_vision_metadata_without_decoding() {
    // Matroska Block Additional Mapping (dvvC), DASH-IF IOP v4.2 Annex C.2.
    let mut record = [0; 24];
    record[..5].copy_from_slice(&[1, 0, 0x10, 0x35, 0x10]);
    let mapping = element(
        0x41e4,
        [element(0x41ed, record), element(0x41e7, b"dvvC")].concat(),
    );
    let colour = element(
        0x55b0,
        [
            element(0x55b1, [9]),
            element(0x55b2, [10]),
            element(0x55b9, [1]),
            element(0x55ba, [16]),
            element(0x55bb, [9]),
            element(0x55bc, 1000u16.to_be_bytes()),
            element(0x55bd, 400u16.to_be_bytes()),
            element(0x55d0, element(0x55d9, 1000f32.to_be_bytes())),
        ]
        .concat(),
    );
    let picture = element(
        0xe0,
        [
            element(0xb0, 3840u16.to_be_bytes()),
            element(0xba, 2160u16.to_be_bytes()),
            colour,
        ]
        .concat(),
    );
    let result = parse(&video([mapping, picture].concat())).unwrap();
    let track = &result.tracks[0];
    assert_eq!(track.kind, Kind::Video);
    assert_eq!(
        track.video,
        Some(Video {
            width: Some(3840),
            height: Some(2160),
            matrix: Some(9),
            primaries: Some(9),
            transfer: Some(16),
            bit_depth: Some(10),
            full_range: Some(false),
            max_cll: Some(1000),
            max_fall: Some(400),
            mastering_display: true,
            dolby_vision_profile: Some(8),
        })
    );
}

#[test]
fn rejects_invalid_dimensions_and_truncated_hdr_data() {
    for field in [
        element(0xb0, [0]),
        element(0xba, u64::MAX.to_be_bytes()),
        element(0x55b0, element(0x55d0, [0x55, 0xd9, 0x84, 0x00])),
        element(0x55b0, element(0x55b2, [1, 0])),
    ] {
        invalid(&video(element(0xe0, field)));
    }
    invalid(&video(element(
        0x41e4,
        [element(0x41e7, b"dvcC"), element(0x41ed, [1, 0])].concat(),
    )));
}

fn chapter(uid: u8, start: u64, content: Vec<u8>) -> Vec<u8> {
    element(
        0xb6,
        [
            element(0x73c4, [uid]),
            element(0x91, start.to_be_bytes()),
            content,
        ]
        .concat(),
    )
}

#[test]
fn selects_default_edition_and_reads_nested_chapter_times_in_nanoseconds() {
    let title = element(0x80, element(0x85, "Abspann und Grüße"));
    let chapters = element(
        0x1043a770,
        [
            element(0x45b9, chapter(1, 0, vec![])),
            element(
                0x45b9,
                [
                    chapter(2, 10, [title, chapter(3, 500, vec![])].concat()),
                    element(0x45db, [1]),
                ]
                .concat(),
            ),
        ]
        .concat(),
    );
    let file = document([info(vec![]), audio(), chapters].concat());
    assert_eq!(
        parse(&file).unwrap().chapters,
        [
            Chapter {
                start: Duration::from_nanos(10),
                title: Some("Abspann und Grüße".into())
            },
            Chapter {
                start: Duration::from_nanos(500),
                title: None
            },
        ]
    );
}

#[test]
fn rejects_missing_chapter_timestamp_and_excessive_nesting() {
    let deeply_nested = (1..=64).fold(vec![], |child, uid| chapter(uid, 0, child));
    for malformed in [deeply_nested, element(0xb6, element(0x73c4, [1]))] {
        let chapters = element(0x1043a770, element(0x45b9, malformed));
        invalid(&document([info(vec![]), audio(), chapters].concat()));
    }
}

fn cue(track: u8, time: u64, position: u64, relative: Option<u8>) -> Vec<u8> {
    let location = element(
        0xb7,
        [
            element(0xf7, [track]),
            element(0xf1, position.to_be_bytes()),
            relative.map(|pos| element(0xf0, [pos])).unwrap_or_default(),
        ]
        .concat(),
    );
    element(0xbb, [location, element(0xb3, time.to_be_bytes())].concat())
}

fn indexed(cues: Vec<u8>) -> Vec<u8> {
    // Segment data starts at 44. Info is 37 and Tracks is 47 bytes.
    // The cluster at 128 starts with an 8-byte header and a 6-byte Timestamp.
    let timing = info(element(0x2ad7b1, 2_000_000u32.to_be_bytes()));
    let cluster = element(
        0x1f43b675,
        [
            element(0xe7, [1]),
            element(0xa3, [0x81, 0, 0, 0x80, 0]),
            element(0xa3, [0x81, 0, 1, 0x80, 1]),
        ]
        .concat(),
    );
    document([timing, audio(), cluster, element(0x1c53bb6b, cues)].concat())
}

#[test]
fn resolves_segment_and_cluster_relative_cues_to_absolute_offsets() {
    let file = indexed([cue(1, 1, 84, None), cue(1, 2, 84, Some(16))].concat());
    assert_eq!(&file[128..132], [0x1f, 0x43, 0xb6, 0x75]);
    assert_eq!(file[152], 0xa3);
    assert_eq!(
        parse(&file).unwrap().seek_points,
        [
            SeekPoint {
                track: 1,
                time: Duration::from_millis(2),
                offset: 128
            },
            SeekPoint {
                track: 1,
                time: Duration::from_millis(4),
                offset: 152
            },
        ]
    );
}

#[test]
fn rejects_cues_with_missing_fields_and_invalid_references() {
    for point in [
        cue(1, 1, 0, None),
        cue(2, 1, 84, None),
        cue(1, 1, u64::MAX, None),
        cue(1, u64::MAX, 84, None),
        cue(1, 1, 84, Some(26)),
        element(0xbb, element(0xb3, [1])),
        element(
            0xbb,
            element(0xb7, [element(0xf7, [1]), element(0xf1, [84])].concat()),
        ),
    ] {
        invalid(&indexed(point));
    }
}

#[test]
fn reads_cues_after_unknown_size_segment_and_cluster() {
    let mut file = indexed(cue(1, 2, 84, Some(16)));
    // A four-byte all-ones VINT_DATA marks an unknown size.
    file[40..44].copy_from_slice(&0x1fff_ffffu32.to_be_bytes());
    file[132..136].copy_from_slice(&0x1fff_ffffu32.to_be_bytes());
    assert_eq!(
        parse(&file).unwrap().seek_points,
        [SeekPoint {
            track: 1,
            time: Duration::from_millis(4),
            offset: 152
        },]
    );
}

#[test]
fn ebml_size_limit_applies_to_the_body_and_allows_compatible_newer_writers() {
    // RFC 8794 §11.2.5. Only the body must use one-byte size VINTs here.
    let header = element(
        0x1a45dfa3,
        [
            element(0x42f3, [1]),
            element(0x4282, "matroska"),
            element(0x4287, [5]),
            element(0x4285, [4]),
        ]
        .concat(),
    );
    let body = b"\x18\x53\x80\x67\xab\
                 \x15\x49\xa9\x66\x8c\x4d\x80\x83GMS\x57\x41\x83GMS\
                 \x16\x54\xae\x6b\x95\xae\x93\xd7\x81\x01\x73\xc5\x81\x01\
                 \x83\x81\x02\x86\x85A_AC3\xe1\x80";
    let result = parse(&[&header[..], body].concat()).unwrap();
    assert_eq!(result.tracks[0].codec.as_deref(), Some("A_AC3"));
}

// #94. RFC 9559 §§5.1.6 and 21 and RFC 8081 §4.4. The synthetic payloads
// exercise font identification and byte delivery only, never rendering.
mod attachments {
    use super::{Cursor, audio, document, element};
    use crate::mkv::attachments::{Font, extract, list};

    #[test]
    fn configured_fonts_and_attachments_share_safe_names_and_signatures() {
        use crate::mkv::attachments::font_mime;
        assert_eq!(font_mime("Meadow.otf", b"OTTO"), Some("font/otf"));
        assert_eq!(font_mime("Été.TTF", b"\0\x01\0\0"), Some("font/ttf"));
        assert_eq!(
            font_mime(&format!("{}.otf", "a".repeat(251)), b"OTTO"),
            Some("font/otf")
        );
        for name in [
            "NUL.otf",
            "../Sky.otf",
            "Sky.ttf",
            "Sky.otf\0x.otf",
            &format!("{}.otf", "a".repeat(252)),
        ] {
            assert_eq!(font_mime(name, b"OTTO"), None);
        }
    }

    const TTF: &[u8] = b"\x00\x01\x00\x00synthetic bytes\x00";
    const OTF: &[u8] = b"OTTOsynthetic bytes\xff";

    fn attached(uid: u8, name: &str, mime: &str, data: &[u8]) -> Vec<u8> {
        element(
            0x61a7,
            [
                element(0x465c, data),
                element(0x4660, mime),
                element(0x46ae, [uid]),
                element(0x466e, name),
            ]
            .concat(),
        )
    }

    fn file(entries: Vec<u8>) -> Cursor<Vec<u8>> {
        Cursor::new(document([audio(), element(0x1941a469, entries)].concat()))
    }

    #[test]
    fn fonts_keep_their_file_order_across_unrelated_attachments() {
        let mut movie = file(
            [
                attached(31, "art.jpg", "image/jpeg", b"unrelated"),
                attached(17, "Été Bold.TTF", "font/ttf", TTF),
                attached(3, "Mono.otf", "application/vnd.ms-opentype", OTF),
            ]
            .concat(),
        );
        assert_eq!(
            list(&mut movie).unwrap(),
            [
                Font {
                    ordinal: 1,
                    file_name: "Été Bold.TTF".into(),
                    mime_type: "font/ttf".into()
                },
                Font {
                    ordinal: 2,
                    file_name: "Mono.otf".into(),
                    mime_type: "application/vnd.ms-opentype".into()
                },
            ]
        );
        assert_eq!(
            extract(&mut movie, 2)
                .unwrap()
                .map(|(_, data)| data)
                .as_deref(),
            Some(OTF)
        );
        assert_eq!(
            extract(&mut movie, 1)
                .unwrap()
                .map(|(_, data)| data)
                .as_deref(),
            Some(TTF)
        );
        assert_eq!(extract(&mut movie, 0).unwrap(), None);
        assert_eq!(extract(&mut movie, 3).unwrap(), None);
    }

    #[test]
    fn official_and_legacy_font_types_keep_their_declared_mime() {
        for (name, mime, bytes) in [
            ("S.ttf", "application/x-font-ttf", TTF),
            ("S.ttf", "application/x-truetype-font", TTF),
            ("S.otf", "application/x-truetype-font", OTF),
            ("S.otf", "font/otf", OTF),
            ("S.otf", "font/OTF", TTF),
            ("S.ttf", "font/sfnt", TTF),
            ("S.otf", "application/font-sfnt", OTF),
        ] {
            let mut movie = file(attached(1, name, mime, bytes));
            let fonts = list(&mut movie).unwrap();
            assert_eq!(fonts.len(), 1, "{name} {mime}");
            assert_eq!(fonts[0].mime_type, mime);
            let (font, data) = extract(&mut movie, 0).unwrap().unwrap();
            assert_eq!(font, fonts[0]);
            assert_eq!(data, bytes);
        }
    }

    #[test]
    fn unsafe_or_incomplete_attachments_do_not_hide_a_later_font() {
        for (name, mime, bytes) in [
            ("../Sky.ttf", "font/ttf", TTF),
            ("..\\Sky.ttf", "font/ttf", TTF),
            ("C:Sky.ttf", "font/ttf", TTF),
            ("nul.ttf", "font/ttf", TTF),
            ("com1.regular.ttf", "font/ttf", TTF),
            ("LPT².ttf", "font/ttf", TTF),
            ("foo.ttf\0/secret", "font/ttf", TTF),
            ("new\nline.ttf", "font/ttf", TTF),
            ("evil\u{202e}.ttf", "font/ttf", TTF),
            (".ttf", "font/ttf", TTF),
            ("readme.txt", "font/ttf", TTF),
            ("Sky.ttf", "font/ttf\r\nX-Spoof: 1", TTF),
            ("Sky.ttf", "font/ttf\0text/html", TTF),
            ("Sky.ttf", "text/html", TTF),
            ("Sky.ttf", "font/ttf", OTF),
            ("Sky.ttf", "font/ttf", b"\0\x01\0\0"),
            ("Sky.ttf", "font/ttf", b"unrelated data"),
            ("Sky.otf", "font/ttf", TTF),
            ("Sky.ttf", "font/otf", OTF),
            (&format!("{}.ttf", "x".repeat(252)), "font/ttf", TTF),
        ] {
            let mut movie = file(
                [
                    attached(21, name, mime, bytes),
                    attached(22, "Good.ttf", "font/ttf", TTF),
                ]
                .concat(),
            );
            let fonts = list(&mut movie).unwrap();
            assert_eq!(fonts.len(), 1, "{name:?} {mime:?} {bytes:?}");
            assert_eq!(fonts[0].ordinal, 1);
            assert_eq!(extract(&mut movie, 0).unwrap(), None);
        }
    }

    #[test]
    fn incomplete_files_consume_an_ordinal_without_advertising_or_delivering_data() {
        let fields = [
            element(0x466e, "Skipped.ttf"),
            element(0x4660, "font/ttf"),
            element(0x465c, TTF),
            element(0x46ae, [1]),
        ];
        let mut entries = attached(0, "EmptyUID.ttf", "font/ttf", TTF);
        for missing in 0..4 {
            let mut partial = fields.to_vec();
            partial.remove(missing);
            entries.extend(element(0x61a7, partial.concat()));
        }
        entries.extend(attached(4, "Good.ttf", "font/ttf", TTF));
        let mut movie = file(entries);
        let fonts = list(&mut movie).unwrap();
        assert_eq!(fonts.len(), 1);
        assert_eq!(fonts[0].ordinal, 5);
        for index in 0..5 {
            assert_eq!(extract(&mut movie, index).unwrap(), None);
        }
    }

    #[test]
    fn skips_block_bytes_in_unknown_length_clusters_before_attachments() {
        let decoy = element(0x1941a469, attached(1, "Decoy.ttf", "font/ttf", TTF));
        let file = document(
            [
                audio(),
                vec![0x1f, 0x43, 0xb6, 0x75, 0xff],
                element(0xe7, [0]),
                element(0xa3, [vec![0x81, 0, 0, 0x80], decoy].concat()),
                element(0x1941a469, attached(2, "Real.otf", "font/otf", OTF)),
            ]
            .concat(),
        );
        let mut movie = Cursor::new(file);
        assert_eq!(
            extract(&mut movie, 0)
                .unwrap()
                .map(|(_, data)| data)
                .as_deref(),
            Some(OTF)
        );
        assert_eq!(list(&mut movie).unwrap().len(), 1);
    }

    fn rejected(mut movie: Cursor<Vec<u8>>) {
        assert_eq!(
            extract(&mut movie, 0).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(
            list(&mut movie).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn rejects_late_corruption_or_ambiguity_before_serving_the_first_font() {
        let first = attached(1, "First.ttf", "font/ttf", TTF);
        let duplicate = element(0x61a7, [element(0x465c, []), element(0x465c, OTF)].concat());
        rejected(file([first.clone(), duplicate].concat()));
        // A declared 16-byte field does not fit inside this AttachedFile.
        rejected(file(
            [first.clone(), element(0x61a7, [0x46, 0x5c, 0x90])].concat(),
        ));
        let mut extra = file(first.clone()).into_inner();
        extra.extend(document(audio()));
        rejected(Cursor::new(extra));
        let attachments = element(0x1941a469, first);
        rejected(Cursor::new(document(
            [audio(), attachments.clone(), attachments].concat(),
        )));
    }

    #[test]
    fn counts_unsupported_files_toward_the_attachment_limit() {
        let mut entries = attached(1, "First.ttf", "font/ttf", TTF);
        for id in 2..=128 {
            entries.extend(attached(id, "Cover.jpg", "image/jpeg", b"unrelated"));
        }
        assert_eq!(list(&mut file(entries.clone())).unwrap().len(), 1);
        entries.extend(attached(129, "Cover.jpg", "image/jpeg", b"unrelated"));
        rejected(file(entries));
    }

    #[test]
    fn skips_oversized_fonts_without_consuming_the_remaining_read_budget() {
        let mut large = TTF.to_vec();
        large.resize(16 * 1024 * 1024 + 1, 0);
        let mut movie = file(
            [
                attached(1, "Large.ttf", "font/ttf", &large),
                attached(2, "Small.ttf", "font/ttf", TTF),
            ]
            .concat(),
        );
        assert_eq!(extract(&mut movie, 0).unwrap(), None);
        assert_eq!(
            extract(&mut movie, 1)
                .unwrap()
                .map(|(_, data)| data)
                .as_deref(),
            Some(TTF)
        );
    }
}
