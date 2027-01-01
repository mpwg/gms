// SPDX-License-Identifier: AGPL-3.0-or-later

//! AV1, Opus and forced WebVTT marker movie. See contracts/media/av1-mkv.md.

mod av1_mkv;

use gms_media::{
    Kind,
    mkv::{inspect, subtitles},
    subtitle::Format,
};
use std::io::Cursor;
use std::time::Duration;

#[test]
fn three_tracks_and_a_forced_marker_on_the_second_picture() {
    check_tracks(av1_mkv::movie(), 1);
    check_tracks(av1_mkv::stereo_movie(), 2);
}

fn check_tracks(data: Vec<u8>, channels: u32) {
    assert_eq!(data.len(), 1531);
    let mut reader = Cursor::new(data.as_slice());
    let result = inspect(&mut reader, 4096).expect("a bounded metadata inspection");
    assert_eq!(result.duration, Some(Duration::from_millis(120)));
    assert_eq!(result.tracks.len(), 3);
    for (track, (number, kind, codec)) in result.tracks.iter().zip([
        (1, Kind::Video, "V_AV1"),
        (2, Kind::Audio, "A_OPUS"),
        (3, Kind::Subtitle, "S_TEXT/WEBVTT"),
    ]) {
        assert_eq!(
            (track.number, track.kind, track.codec.as_deref()),
            (number, kind, Some(codec))
        );
        assert_eq!(track.enabled, Some(true));
    }
    let v = result.tracks[0].video.as_ref().unwrap();
    assert_eq!(
        (v.width, v.height, v.bit_depth),
        (Some(3840), Some(2160), Some(8))
    );
    assert_eq!(
        (v.primaries, v.transfer, v.matrix, v.full_range),
        (Some(1), Some(1), Some(1), Some(false))
    );
    let a = result.tracks[1].audio.as_ref().unwrap();
    assert_eq!((a.channels, a.sample_rate), (Some(channels), Some(48_000)));
    let text = &result.tracks[2];
    assert_eq!(
        (text.forced, text.default, text.language.as_deref()),
        (Some(true), Some(false), Some("eng"))
    );
    assert_eq!(result.seek_points.len(), 4);
    for (point, (track, time)) in result
        .seek_points
        .iter()
        .zip([(1, 0), (1, 40), (3, 40), (1, 80)])
    {
        assert_eq!(
            (point.track, point.time),
            (track, Duration::from_millis(time))
        );
        let mut target = &data[point.offset as usize..];
        if track == 1 {
            let mut cluster = take(&mut target, 0x1f43b675);
            assert_eq!(take(&mut cluster, 0xe7), &[time as u8]);
        } else {
            let group = take(&mut target, 0xa0);
            assert_eq!(find(group, 0xa1), b"\x83\x00\x00\x00Marker");
        }
    }
    assert_eq!(
        subtitles::exportable(&mut reader).unwrap(),
        [(3, Format::WebVtt)]
    );
    assert_eq!(
        subtitles::extract(&mut reader, 3, Format::WebVtt).unwrap(),
        b"WEBVTT\n\n00:00:00.040 --> 00:00:00.080\nMarker\n\n"
    );
    assert!(subtitles::extract(&mut reader, 2, Format::WebVtt).is_err());
}

// Independently walk the known, sized EBML elements to check actual payloads.
fn field<'a>(input: &mut &'a [u8]) -> (u32, &'a [u8]) {
    let id_len = 1 + input[0].leading_zeros() as usize;
    let id = input[..id_len]
        .iter()
        .fold(0, |id, &b| (id << 8) | u32::from(b));
    let bytes = &input[id_len..];
    let size_len = 1 + bytes[0].leading_zeros() as usize;
    let raw = bytes[..size_len]
        .iter()
        .fold(0, |size, &b| (size << 8) | usize::from(b));
    let (payload, rest) = bytes[size_len..].split_at(raw ^ (1 << (7 * size_len)));
    *input = rest;
    (id, payload)
}

fn take<'a>(input: &mut &'a [u8], expected: u32) -> &'a [u8] {
    let (id, payload) = field(input);
    assert_eq!(id, expected);
    payload
}

fn find(mut fields: &[u8], id: u32) -> &[u8] {
    while !fields.is_empty() {
        let (tag, payload) = field(&mut fields);
        if tag == id {
            return payload;
        }
    }
    panic!("missing element {id:x}")
}

#[test]
fn original_av1_packets_interleave_with_six_mono_opus_frames() {
    check_packets(av1_mkv::movie(), 1, 0xf8);
}

#[test]
fn original_av1_packets_interleave_with_six_stereo_opus_frames() {
    check_packets(av1_mkv::stereo_movie(), 2, 0xfc);
}

fn check_packets(data: Vec<u8>, channels: u8, toc: u8) {
    let source: [&[u8]; 3] = [
        include_bytes!("../../../contracts/media/av1/0.obu"),
        include_bytes!("../../../contracts/media/av1/1.obu"),
        include_bytes!("../../../contracts/media/av1/2.obu"),
    ];
    let mut file = data.as_slice();
    take(&mut file, 0x1a45dfa3);
    let mut segment = take(&mut file, 0x18538067);
    assert!(file.is_empty());
    take(&mut segment, 0x1549a966);
    let mut tracks = take(&mut segment, 0x1654ae6b);
    let video = take(&mut tracks, 0xae);
    let audio = take(&mut tracks, 0xae);
    let subtitle = take(&mut tracks, 0xae);
    assert!(tracks.is_empty());

    assert_eq!(find(video, 0x63a2), &[0x81, 0x1f, 0x0c, 0]);
    assert_eq!(find(video, 0x23e383), &40_000_000u32.to_be_bytes());
    let color = find(find(video, 0xe0), 0x55b0);
    assert_eq!(find(color, 0x55b7), &[2]); // centered horizontally
    assert_eq!(find(color, 0x55b8), &[2]); // centered vertically
    assert_eq!(find(audio, 0x23e383), &20_000_000u32.to_be_bytes());
    let settings = find(audio, 0xe1);
    assert_eq!(find(settings, 0x9f), &[channels]);
    assert_eq!(find(settings, 0xb5), &48_000f64.to_be_bytes());
    let head = find(audio, 0x63a2);
    assert_eq!(&head[..8], b"OpusHead");
    assert_eq!(&head[8..12], &[1, channels, 0, 0]); // version, channels, pre-skip
    assert_eq!(&head[12..16], &48_000u32.to_le_bytes());
    assert_eq!(&head[16..], &[0, 0, 0]); // output gain, mapping family
    assert_eq!(find(audio, 0x56aa), &[0]);
    assert_eq!(find(audio, 0x56bb), &80_000_000u32.to_be_bytes());
    assert_eq!(find(subtitle, 0x63a2), b"WEBVTT");

    for (time, picture) in [0, 40, 80].into_iter().zip(source) {
        let mut cluster = take(&mut segment, 0x1f43b675);
        assert_eq!(take(&mut cluster, 0xe7), &[time]);
        let video = take(&mut cluster, 0xa3);
        assert_eq!(&video[..4], &[0x81, 0, 0, 0x80]); // track, offset, keyframe
        assert_eq!(&video[4..], picture);
        assert_eq!(&picture[..4], &[0x12, 0, 0x0a, 0x0f]); // delimiter and 15-byte sequence
        assert_eq!(&picture[4..19], &source[0][4..19]);
        assert_eq!(picture[19], 0x32); // sized Frame OBU
        assert_eq!(picture[20] & 0x80, 0x80);
        let size = usize::from(picture[20] & 0x7f) + 128 * usize::from(picture[21]);
        assert_eq!(picture.len(), 22 + size);
        assert_eq!(picture[22] >> 4, 1); // new, KEY_FRAME, show_frame
        assert_eq!(
            take(&mut cluster, 0xa3),
            &[0x82, 0, 0, 0x80, toc, 0xff, 0xfe]
        );
        if time == 40 {
            let mut group = take(&mut cluster, 0xa0);
            assert_eq!(take(&mut group, 0xa1), b"\x83\x00\x00\x00Marker");
            assert_eq!(take(&mut group, 0x9b), &[40]);
            assert!(group.is_empty());
        }
        assert_eq!(
            take(&mut cluster, 0xa3),
            &[0x82, 0, 20, 0x80, toc, 0xff, 0xfe]
        );
        assert!(cluster.is_empty());
    }
    take(&mut segment, 0x1c53bb6b);
    assert!(segment.is_empty());
}
