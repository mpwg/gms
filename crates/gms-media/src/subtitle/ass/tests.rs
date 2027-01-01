// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{example::EXAMPLE, parse};
use crate::video::hdr::{Frame8, SdrColor};
use std::io::ErrorKind;

fn black(pts: i64) -> Frame8 {
    Frame8 {
        width: 64,
        height: 48,
        pts,
        color: SdrColor::Bt709Limited,
        y: vec![16; 64 * 48],
        cb: vec![128; 32 * 24],
        cr: vec![128; 32 * 24],
    }
}

fn sample(frame: &Frame8, x: usize, y: usize) -> [u8; 3] {
    let c = y / 2 * 32 + x / 2;
    [frame.y[y * 64 + x], frame.cb[c], frame.cr[c]]
}

#[test]
fn two_positioned_styles_paint_their_glyphs_and_average_partial_chroma() {
    let source = black(10_000_000);
    let picture = parse(EXAMPLE).unwrap().burn(&source).unwrap();
    assert_eq!(sample(&picture, 10, 8), [63, 102, 240]);
    assert_eq!(sample(&picture, 8, 8), [16, 128, 128]);
    assert_eq!(sample(&picture, 21, 19), [63, 102, 240]);
    assert_eq!(sample(&picture, 46, 30), [32, 240, 118]);
    assert_eq!(sample(&picture, 44, 30), [16, 156, 126]);
    assert_eq!(sample(&picture, 46, 32)[0], 16);
    assert_eq!(sample(&picture, 46, 34)[0], 32);
    for y in 0..48 {
        for x in 0..64 {
            if !matches!((x, y), (8..=21, 6..=19) | (44..=49, 30..=36)) {
                assert_eq!(sample(&picture, x, y)[0], 16);
            }
            if !matches!((x, y), (8..=23, 6..=21) | (44..=51, 30..=37)) {
                assert_eq!(sample(&picture, x, y), [16, 128, 128]);
            }
        }
    }
    assert_eq!(picture.pts, source.pts);
    assert_eq!(source, black(10_000_000));
}

#[test]
fn odd_position_keeps_text_commas_and_the_uncovered_chroma() {
    let text = EXAMPLE.replace("(44,30)}A", "(31,31)}A,A");
    let mut source = black(13_000_000);
    source.cb.fill(100);
    source.cr.fill(152);
    let output = parse(&text).unwrap().burn(&source).unwrap();
    assert_eq!(sample(&output, 33, 31), [32, 135, 144]);
    assert_eq!(sample(&output, 49, 31), [32, 135, 144]);
    assert_eq!(sample(&output, 30, 31), [16, 100, 152]);
}

#[test]
fn a_seek_recomputes_visibility_on_the_first_frame_in_either_direction() {
    let track = parse(EXAMPLE).unwrap();
    let middle = track.burn(&black(10_000_000)).unwrap();
    assert_eq!(sample(&middle, 10, 8)[0], 63);
    assert_eq!(sample(&middle, 46, 30)[0], 32);
    let later = black(17_500_000);
    assert_eq!(track.burn(&later).unwrap(), later);
    for (pts, red, blue) in [
        (2_499_999, 16, 16),
        (2_500_000, 63, 16),
        (5_000_000, 63, 32),
        (12_500_000, 16, 32),
        (14_999_999, 16, 32),
        (15_000_000, 16, 16),
    ] {
        let out = track.burn(&black(pts)).unwrap();
        assert_eq!(
            (sample(&out, 10, 8)[0], sample(&out, 46, 30)[0]),
            (red, blue),
            "at {pts}"
        );
    }
}

#[test]
fn overlapping_ink_uses_layer_then_dialogue_order() {
    let overlap = EXAMPLE.replace("44,30", "8,6");
    let red_above = overlap.replacen("Dialogue: 0,", "Dialogue: 1,", 1);
    for (text, expected) in [(overlap, [32, 240, 118]), (red_above, [63, 102, 240])] {
        let out = parse(&text).unwrap().burn(&black(10_000_000)).unwrap();
        assert_eq!(sample(&out, 10, 6), expected);
    }
}

#[test]
fn unavailable_fonts_drawings_and_unsupported_styles_never_fall_back() {
    for (from, to) in [
        ("GMS Mono 8", "Unavailable"),
        ("}L", r"\p1}m 0 0 l 1 1"),
        ("}L", "}♫"),
        (r"\pos(8,6)", r"\move(8,6,9,7)"),
        ("&H000000FF", "&H800000FF"),
        ("TV.709", "PC.709"),
        ("GMS Mono 8,16", "GMS Mono 8,15"),
    ] {
        let result = parse(&EXAMPLE.replace(from, to));
        assert_eq!(
            result.err().unwrap().kind(),
            ErrorKind::Unsupported,
            "{from} to {to}"
        );
    }
}

#[test]
fn invalid_times_positions_and_missing_styles_are_rejected() {
    for (from, to) in [
        ("0:00:00.25", "0:00:01.25"),
        ("0:00:00.25", "0:00:60.00"),
        ("0:00:00.25", "0:00:01.2"),
        ("(8,6)", "(18446744073709551615,6)"),
        ("(8,6)", "(49,6)"),
        ("(8,6)", "(8,33)"),
        ("Red,,", "Unknown,,"),
        ("Style: Blue", "Style: Red"),
        ("PlayResY: 48", "PlayResY: 49"),
        ("LayoutResY: 48", "LayoutResY: 46"),
        ("ScriptType: v4.00+", ""),
        ("Format: Layer", "Format: Text"),
        ("&H000000FF", "&H000000ZZ"),
    ] {
        assert!(parse(&EXAMPLE.replace(from, to)).is_err(), "{from} to {to}");
    }
}

#[test]
fn malformed_pictures_fail_even_when_no_cue_is_active() {
    let track = parse(EXAMPLE).unwrap();
    for frame in [
        Frame8 {
            width: usize::MAX,
            ..black(0)
        },
        Frame8 {
            height: 46,
            ..black(0)
        },
        Frame8 {
            y: vec![],
            ..black(0)
        },
        Frame8 {
            cb: vec![],
            ..black(0)
        },
        Frame8 {
            cr: vec![],
            ..black(0)
        },
    ] {
        assert!(track.burn(&frame).is_err());
    }
}

#[test]
fn script_and_visible_work_limits_fail_closed() {
    assert!(parse(&format!("{EXAMPLE};{}", "x".repeat(1 << 20))).is_err());
    let line = EXAMPLE.lines().last().unwrap();
    let repeat = |n| format!("{EXAMPLE}{}", format!("{line}\n").repeat(n));
    assert!(parse(&repeat(4095)).is_err());
    assert!(parse(&repeat(30)).unwrap().burn(&black(10_000_000)).is_ok());
    assert!(
        parse(&repeat(31))
            .unwrap()
            .burn(&black(10_000_000))
            .is_err()
    );
}

#[test]
fn exact_half_code_luma_rounds_up() {
    let text = EXAMPLE.replace("&H000000FF", "&H0050185C");
    let picture = parse(&text).unwrap().burn(&black(10_000_000)).unwrap();
    // Y′ = 16 + 219 × (2126×92 + 7152×24 + 722×80) / 2550000 = 52.5.
    assert_eq!(sample(&picture, 10, 8), [53, 146, 156]);
}
