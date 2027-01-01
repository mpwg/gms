// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify the compressed output as well as the pre-encoding overlays.

#[path = "../src/subtitle/pgs/example.rs"]
mod pgs;

use gms_media::{
    subtitle,
    video::{
        avc::{BurnIn, Profile, Target, encode_burned},
        hdr::{Frame8, SdrColor},
    },
};
use rust_h264::{decoder::OrderedDecoder, nal::parse_annex_b};

const TARGET: Target = Target {
    width: 1920,
    height: 1080,
    fps: 25,
    bitrate_bps: 8_000_000,
    profile: Profile::ConstrainedBaseline,
};

fn symbol() -> Vec<u8> {
    let mut pcs = pgs::FIRST;
    pcs[..4].copy_from_slice(&[7, 128, 4, 56]);
    pcs[15..].fill(0);
    let mut palette = pgs::PALETTE;
    palette[8..11].copy_from_slice(&[235, 128, 128]);
    // Sixteen lines of opaque index 1. Each row terminates with 00 00.
    let mut object = vec![0, 7, 0, 0xc0, 0, 0, 84, 0, 16, 0, 16];
    for _ in 0..16 {
        object.extend([0, 0x90, 1, 0, 0]);
    }
    [
        pgs::visible(3600, &pcs, &pgs::WINDOW, &palette, &object),
        pgs::clear(7200, 1, &pcs),
    ]
    .concat()
}

fn decode(encoded: gms_media::video::avc::Encoded) -> Vec<(rust_h264::decoder::Frame, i64)> {
    let mut decoder = OrderedDecoder::<i64>::new();
    let mut output = Vec::new();
    for packet in encoded.packets {
        for nal in parse_annex_b(&packet.data) {
            output.extend(decoder.decode_nal_with_meta(&nal, packet.pts).unwrap());
        }
    }
    output.extend(decoder.flush_with_meta());
    output
}

fn black(pts: i64) -> Frame8 {
    Frame8 {
        width: 1920,
        height: 1080,
        color: SdrColor::Bt709Limited,
        pts,
        y: vec![16; 1920 * 1080],
        cb: vec![128; 960 * 540],
        cr: vec![128; 960 * 540],
    }
}

#[test]
fn the_forced_pgs_symbol_survives_encoding_and_clears_on_the_first_frame_after_its_end() {
    let source = [0, 400_000, 800_000].map(black);
    let track = subtitle::pgs::parse(&symbol()).unwrap();
    let encoded = encode_burned(
        &source,
        TARGET,
        BurnIn::Pgs {
            track: &track,
            forced_only: true,
        },
    )
    .unwrap();
    let output = decode(encoded);
    assert_eq!(output.len(), 3);
    for (i, (frame, pts)) in output.iter().enumerate() {
        assert_eq!(*pts, source[i].pts);
        let y = frame.y[8 * 1920 + 8];
        assert!(
            y.abs_diff([16, 235, 16][i]) <= 12,
            "unexpected luma {y} at {pts}"
        );
        assert!(frame.y[8 * 1920 + 40].abs_diff(16) <= 12);
        assert!(source[i].y.iter().all(|&y| y == 16));
    }
}

#[test]
fn mismatched_canvases_fail_instead_of_omitting_the_selected_track() {
    let track = subtitle::pgs::parse(&pgs::example()).unwrap();
    assert_eq!(
        encode_burned(
            &[black(0)],
            TARGET,
            BurnIn::Pgs {
                track: &track,
                forced_only: false
            }
        )
        .unwrap_err()
        .kind(),
        std::io::ErrorKind::InvalidInput
    );
}

#[path = "../src/subtitle/ass/example.rs"]
mod ass;

#[test]
fn ass_uses_the_absolute_presentation_time_when_encoding_after_a_seek() {
    let script = ass::EXAMPLE
        .replace("X: 64", "X: 1920")
        .replace("Y: 48", "Y: 1080")
        .replace("Mono 8,16", "Mono 8,64")
        .replace("(8,6)", "(160,160)");
    let track = subtitle::ass::parse(&script).unwrap();
    let source = [black(12_100_000), black(12_500_000)];
    let encoded = encode_burned(&source, TARGET, BurnIn::Ass(&track)).unwrap();
    let output = decode(encoded);
    assert_eq!(output.len(), 2);
    for (i, (frame, pts)) in output.iter().enumerate() {
        assert_eq!(*pts, source[i].pts);
        let y = frame.y[172 * 1920 + 172];
        assert!(
            y.abs_diff([63, 16][i]) <= 12,
            "unexpected ASS luma {y} at {pts}"
        );
    }
}
