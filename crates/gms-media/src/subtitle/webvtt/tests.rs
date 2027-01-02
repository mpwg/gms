// SPDX-License-Identifier: AGPL-3.0-or-later

//! #94. Jellyfin 12.4.0 GetSubtitle and GetSubtitleWithTicks, observed
//! with an external synthetic SRT. Compare the entire UTF-8 response.

use super::{Format, Window, render};
use std::io::ErrorKind;

const SRT: &[u8] = b"1\n00:00:02,000 --> 00:00:03,000\nAurora\n\n\
                    2\n00:00:12,000 --> 00:00:13,000\nTwilight\n\n";

#[test]
fn subrip_cues_use_webvtt_timestamps_and_keep_their_full_end() {
    for (start_ticks, end_ticks, expected) in [
        (
            0,
            None,
            "WEBVTT\n\n00:00:02.000 --> 00:00:03.000\nAurora\n\n00:00:12.000 --> 00:00:13.000\nTwilight",
        ),
        (
            50_000_000,
            None,
            "WEBVTT\n\n00:00:07.000 --> 00:00:08.000\nTwilight",
        ),
        (
            25_000_000,
            Some(125_000_000),
            "WEBVTT\n\n00:00:00.000 --> 00:00:00.500\nAurora\n\n00:00:09.500 --> 00:00:10.500\nTwilight",
        ),
        (
            25_000_000,
            Some(120_000_000),
            "WEBVTT\n\n00:00:00.000 --> 00:00:00.500\nAurora\n\n00:00:09.500 --> 00:00:10.500\nTwilight",
        ),
    ] {
        let window = Window {
            start_ticks,
            end_ticks,
            ..Window::default()
        };
        assert_eq!(
            render(Format::Srt, SRT, window).unwrap(),
            expected.as_bytes(),
            "{window:?}"
        );
    }
}

#[test]
fn copied_timestamps_still_filter_earlier_cues() {
    let window = Window {
        start_ticks: 50_000_000,
        copy_timestamps: true,
        ..Window::default()
    };
    assert_eq!(
        render(Format::Srt, SRT, window).unwrap(),
        b"WEBVTT\n\n00:00:12.000 --> 00:00:13.000\nTwilight"
    );
}

#[test]
fn fixed_time_map_includes_boundary_cues_and_empty_windows() {
    for (start_ticks, expected) in [
        (
            0,
            "\n\n00:00:02.000 --> 00:00:03.000\nAurora\n\n00:00:12.000 --> 00:00:13.000\nTwilight",
        ),
        (
            30_000_000,
            "\n\n00:00:00.000 --> 00:00:00.000\nAurora\n\n00:00:09.000 --> 00:00:10.000\nTwilight",
        ),
        (140_000_000, ""),
    ] {
        let window = Window {
            start_ticks,
            add_time_map: true,
            ..Window::default()
        };
        let expected =
            format!("WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000{expected}");
        assert_eq!(
            render(Format::Srt, SRT, window).unwrap(),
            expected.as_bytes(),
            "{window:?}"
        );
    }
}

// GMS text format and resource limits, independent of Jellyfin probes.
#[test]
fn filtering_resolves_ticks_before_converting_to_milliseconds() {
    let window = Window {
        start_ticks: 30_000_001,
        end_ticks: Some(119_999_999),
        ..Window::default()
    };
    assert_eq!(render(Format::Srt, SRT, window).unwrap(), b"WEBVTT");
}

#[test]
fn multiline_utf8_with_bom_and_crlf_keeps_hour_and_millisecond_precision() {
    let input = "\u{feff}1\r\n01:00:00,005 --> 01:00:00,012\r\nGrüsse\r\nWelt\r\n";
    let window = Window {
        start_ticks: 100_000,
        ..Window::default()
    };
    assert_eq!(
        render(Format::Srt, input.as_bytes(), window).unwrap(),
        "WEBVTT\n\n00:59:59.995 --> 01:00:00.002\nGrüsse\nWelt".as_bytes()
    );
}

#[test]
fn no_partial_response_for_malformed_text_or_invalid_times() {
    for bad in [
        "malformed",
        "3\n00:00:13,000 --> 00:00:14,000",
        "3\n00:00:13,000 --> 00:00:12,000\nbackwards",
        "3\n00:00:13,000 --> 00:00:60,000\nseconds",
        "3\n00:00:13,000 --> 00:60:00,000\nminutes",
        "3\n00:00:13,000 --> 18446744073709551615:00:00,000\noverflow",
        "3\n00:00:13,000 --> 00:00:14,000\n\0",
    ] {
        let input = [SRT, bad.as_bytes()].concat();
        assert_eq!(
            render(Format::Srt, &input, Window::default())
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData,
            "{bad}"
        );
    }
}

#[test]
fn rejects_oversized_input_and_expansion_beyond_eight_mib() {
    let mut input = b"1\n00:00:01,000 --> 00:00:02,000\n".to_vec();
    input.resize(8 * 1024 * 1024 + 1, b'x');
    let after_last = Window {
        start_ticks: u64::MAX,
        ..Window::default()
    };
    assert!(render(Format::Srt, &input, after_last).is_err());
    input.pop();
    assert_eq!(render(Format::Srt, &input, after_last).unwrap(), b"WEBVTT");
    assert!(render(Format::Srt, &input, Window::default()).is_err());
}

#[test]
fn bitmap_tracks_are_never_parsed_as_captions() {
    assert_eq!(
        render(Format::Pgs, SRT, Window::default())
            .unwrap_err()
            .kind(),
        ErrorKind::Unsupported
    );
}

// https://www.w3.org/TR/webvtt1/ §§4.1–4.2, including short timestamps.
#[test]
fn webvtt_keeps_cue_identifiers_settings_and_relative_inline_timing() {
    let input = "WEBVTT example\n\nNOTE context\n\n00:00.250 --> 00:00.750\nOne\n\n\
                 scene-2\n00:01.000 --> 00:02.500 align:start\n<b>Two</b>\n<00:01.500>Three\n\n";
    let window = Window {
        start_ticks: 10_000_000,
        ..Window::default()
    };
    let expected = b"WEBVTT\n\nscene-2\n00:00:00.000 --> 00:00:01.500 align:start\n\
                     <b>Two</b>\n<00:00:00.500>Three";
    assert_eq!(
        render(Format::WebVtt, input.as_bytes(), window).unwrap(),
        expected
    );
}

#[test]
fn region_references_and_styles_survive_a_seek() {
    let input = b"WEBVTT\n\nSTYLE\n::cue { color: red }\n\nREGION\nid:sky\nwidth:50%\n\n\
                  00:02.500 --> 00:05.000 region:sky\nSunset";
    let window = Window {
        start_ticks: 20_000_000,
        ..Window::default()
    };
    let expected = b"WEBVTT\n\nSTYLE\n::cue { color: red }\n\nREGION\nid:sky\nwidth:50%\n\n\
                     00:00:00.500 --> 00:00:03.000 region:sky\nSunset";
    assert_eq!(render(Format::WebVtt, input, window).unwrap(), expected);
}

#[test]
fn clipped_inline_timestamps_cannot_create_empty_cue_lines() {
    let input = b"WEBVTT\n\n00:00.000 --> 00:05.000\nSky\n<00:00.500>\nSea\n<00:01.500>";
    let window = Window {
        start_ticks: 20_000_000,
        ..Window::default()
    };
    assert_eq!(
        render(Format::WebVtt, input, window).unwrap(),
        b"WEBVTT\n\n00:00:00.000 --> 00:00:03.000\nSky\nSea"
    );
}

#[test]
fn webvtt_with_no_matching_cues_contains_only_one_time_map() {
    let input =
        b"WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000\n\n00:01.000 --> 00:02.000\nOne";
    let window = Window {
        start_ticks: 30_000_000,
        add_time_map: true,
        ..Window::default()
    };
    assert_eq!(
        render(Format::WebVtt, input, window).unwrap(),
        b"WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000"
    );
}

#[test]
fn malformed_webvtt_cannot_smuggle_another_timing_line() {
    for bad in [
        "WEBVTT\n00:01.000 --> 00:02.000\nOne\n\n",
        "WEBVTT\n\n00:01.000 --> 00:02.000 --> 00:03.000\nOne",
        "WEBVTT\n\n00:01.000 --> 00:02.000\nOne\n00:05.000 --> 00:06.000\nTwo",
        "WEBVTT\n\n00:01.000 --> 00:02.000\n<00:04.000>One",
    ] {
        assert_eq!(
            render(Format::WebVtt, bad.as_bytes(), Window::default())
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData,
            "{bad}"
        );
    }
}

// ASS v4+ [Events], as exported by the Matroska subtitle reader.
const ASS: &str = "[Script Info]\nScriptType: v4.00+\n\n[Events]\n\
                    Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

#[test]
fn ass_dialogue_keeps_plain_text_line_breaks_and_centiseconds() {
    let input = format!(
        "{ASS}Comment: note\n\
        Dialogue: 0,0:00:00.01,0:00:00.90,Default,,0,0,0,,First\n\
        Dialogue: 0,0:00:01.25,0:00:02.30,Default,,0,0,0,,{{\\pos(8,6)}}Sky, sea\\N2 < 3 & 4\n"
    );
    let window = Window {
        start_ticks: 10_000_000,
        ..Window::default()
    };
    assert_eq!(
        render(Format::Ass, input.as_bytes(), window).unwrap(),
        b"WEBVTT\n\n00:00:00.250 --> 00:00:01.300\nSky, sea\n2 &lt; 3 &amp; 4"
    );
}

#[test]
fn broken_ass_dialogue_is_not_delivered_as_partial_text() {
    for bad in [
        "missing fields",
        "0,0:00:01.00,0:00:02.00,Default,,0,0,0,,A{\\pos(8,6)",
    ] {
        let input = format!("{ASS}Dialogue: {bad}");
        assert_eq!(
            render(Format::Ass, input.as_bytes(), Window::default())
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData
        );
    }
}

#[test]
fn vector_commands_are_not_displayed_as_dialogue() {
    let input =
        format!("{ASS}Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{{\\p1}}m 0 0 l 20 20");
    assert_eq!(
        render(Format::Ass, input.as_bytes(), Window::default())
            .unwrap_err()
            .kind(),
        ErrorKind::Unsupported
    );
}
