// SPDX-License-Identifier: AGPL-3.0-or-later

//! Independent output checks for the short Matroska AV1, Opus and WebVTT clip.

mod av1_mkv;
use gms_media::{
    mkv::adapt::lower,
    video::avc::{Profile, Target},
};
use rust_h264::{
    decoder::OrderedDecoder,
    nal::{NalUnitType, parse_annex_b, parse_sps_info},
};
use std::io::{Cursor, ErrorKind};

const TARGET: Target = Target {
    width: 1920,
    height: 1080,
    fps: 25,
    bitrate_bps: 8_000_000,
    profile: Profile::ConstrainedBaseline,
};

#[test]
fn lower_profile_preserves_the_picture_order_sound_and_subtitle_clock() {
    check_adaptation(av1_mkv::movie(), [0xf8, 0xff, 0xfe]);
}

#[test]
fn lower_profile_preserves_stereo_opus_and_the_subtitle_clock() {
    check_adaptation(av1_mkv::stereo_movie(), [0xfc, 0xff, 0xfe]);
}

fn check_adaptation(movie: Vec<u8>, opus: [u8; 3]) {
    let result = lower(&mut Cursor::new(movie), 1, 2, 3, TARGET).unwrap();
    let mut decoder = OrderedDecoder::<i64>::new();
    let mut output = Vec::new();
    let mut avc = false;
    for packet in result.video.packets {
        for unit in parse_annex_b(&packet.data) {
            if unit.nal_unit_type == NalUnitType::Sps {
                let sps = parse_sps_info(&unit).unwrap();
                assert_eq!(
                    (sps.profile, sps.primaries, sps.transfer, sps.matrix),
                    (66, 1, 1, 1)
                );
                assert!(!sps.full_range);
                avc = true;
            }
            output.extend(decoder.decode_nal_with_meta(&unit, packet.pts).unwrap());
        }
    }
    output.extend(decoder.flush_with_meta());
    assert!(avc);
    assert_eq!(output.len(), 3);
    let colors = [
        [32, 96, 160],
        [80, 144, 72],
        [160, 172, 212],
        [224, 128, 128],
    ];
    for (i, (frame, pts)) in output.iter().enumerate() {
        assert_eq!(*pts, [0, 400_000, 800_000][i]);
        assert_eq!((frame.width, frame.height), (1920, 1080));
        for (area, (x, y)) in [(480, 270), (1440, 270), (480, 810), (1440, 810)]
            .into_iter()
            .enumerate()
        {
            let c = 960 * (y / 2) + x / 2;
            let actual = [frame.y[y * 1920 + x], frame.u[c], frame.v[c]];
            let expected = colors[(area + i) % 4];
            eprintln!("{pts} area {area} {actual:?}");
            assert!(
                actual
                    .into_iter()
                    .zip(expected)
                    .all(|(v, t)| v.abs_diff(t) <= 4),
                "expected {expected:?}"
            );
        }
    }
    assert_eq!(result.opus.len(), 6);
    for (i, packet) in result.opus.iter().enumerate() {
        assert_eq!(packet.pts, i as i64 * 200_000);
        assert_eq!(packet.data, opus);
    }
    assert_eq!(
        result.webvtt,
        b"WEBVTT\n\n00:00:00.040 --> 00:00:00.080\nMarker\n\n"
    );
}

#[test]
fn absent_or_wrong_track_numbers_never_switch_to_another_stream() {
    for (v, a, s) in [(1, 2, 8), (2, 1, 3), (1, 3, 2)] {
        assert!(
            matches!(lower(&mut Cursor::new(av1_mkv::movie()),v,a,s,TARGET),Err(e) if matches!(e.kind(),ErrorKind::InvalidData|ErrorKind::NotFound|ErrorKind::Unsupported))
        );
    }
}
