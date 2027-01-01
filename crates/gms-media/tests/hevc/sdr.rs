// SPDX-License-Identifier: AGPL-3.0-or-later

//! Independent, exact SDR panel values from contracts/media/hevc-sdr.md.

use super::{
    hevc_vectors::{self, Sdr},
    sample,
};
use gms_media::video::{
    Color,
    hdr::{SdrColor, to_sdr},
    hevc,
};
use std::io::ErrorKind;

const TICKS: [i64; 3] = [1_200_000, 1_600_000, 2_000_000];
const MAIN: [[u16; 3]; 3] = [[64, 96, 159], [128, 128, 127], [192, 160, 95]];
const MAIN10: [[u16; 3]; 3] = [[400, 480, 523], [560, 520, 475], [720, 560, 427]];

fn panels<T: Copy + Into<u16>>(planes: [&[T]; 3], width: usize, height: usize, left: [u16; 3]) {
    for (channel, plane) in planes.into_iter().enumerate() {
        let divisor = if channel == 0 { 1 } else { 2 };
        assert_eq!(plane.len(), width * height / (divisor * divisor));
        for (i, panel) in plane.chunks_exact(width / divisor / 4).enumerate() {
            let k = (i % 4) as u16;
            let expected = if channel == 2 {
                left[channel] - k
            } else {
                left[channel] + k
            };
            assert!(
                panel.iter().all(|&code| code.into() == expected),
                "channel {channel}, row {}, panel {k}: expected {expected}",
                i / 4
            );
        }
    }
}

#[test]
fn standalone_sdr_idr_keeps_its_original_samples_and_time() {
    let hd = hevc_vectors::sdr(Sdr::MainHd);
    let eight = hevc::decode_sdr(&[sample(&hd[0])], 1).unwrap();
    assert_eq!(eight.len(), 1);
    let frame = &eight[0];
    assert_eq!(frame.pts, TICKS[0]);
    panels([&frame.y, &frame.cb, &frame.cr], 1920, 1080, MAIN[0]);

    let uhd = hevc_vectors::sdr(Sdr::Main10Uhd);
    let ten = hevc::decode_sdr10(&[sample(&uhd[0])], 1).unwrap();
    assert_eq!(ten.len(), 1);
    let frame = &ten[0];
    assert_eq!(frame.pts, TICKS[0]);
    panels([&frame.y, &frame.cb, &frame.cr], 3840, 2160, MAIN10[0]);
}

#[test]
fn main_sdr_native_8bit_survives_seeks_and_resolution_switches() {
    let hd = hevc_vectors::sdr(Sdr::MainHd);
    let uhd = hevc_vectors::sdr(Sdr::MainUhd);
    for (input, width, height, at, index) in [
        (&uhd, 3840, 2160, 1_600_001, 2),
        (&hd, 1920, 1080, 1_599_999, 1),
        (&uhd, 3840, 2160, 1_599_999, 1),
        (&hd, 1920, 1080, 1_600_001, 2),
    ] {
        let frame = hevc::seek_sdr(&input.each_ref().map(sample), 3, at)
            .unwrap()
            .unwrap();
        assert_eq!(
            (frame.width, frame.height, frame.color),
            (width, height, SdrColor::Bt709Limited)
        );
        assert_eq!(frame.pts, TICKS[index]);
        panels([&frame.y, &frame.cb, &frame.cr], width, height, MAIN[index]);
    }
    assert!(
        hevc::seek_sdr(&hd.each_ref().map(sample), 3, 2_000_001)
            .unwrap()
            .is_none()
    );
}

#[test]
fn main10_sdr_preserves_every_low_bit_and_bypasses_hdr_tone_mapping() {
    let input = hevc_vectors::sdr(Sdr::Main10Uhd);
    let samples = input.each_ref().map(sample);
    for (at, index) in [(1_600_001, 2), (1_599_999, 1), (1_200_000, 0)] {
        let frame = hevc::seek_sdr10(&samples, 3, at).unwrap().unwrap();
        assert_eq!(
            (frame.width, frame.height, frame.color),
            (3840, 2160, Color::Bt709Limited)
        );
        assert_eq!(frame.pts, TICKS[index]);
        panels([&frame.y, &frame.cb, &frame.cr], 3840, 2160, MAIN10[index]);
        assert_eq!(
            to_sdr(&frame).map(drop).unwrap_err().kind(),
            ErrorKind::Unsupported
        );
    }
}

#[test]
fn other_sizes_bit_depths_transfer_curves_and_chroma_locations_are_rejected() {
    let eight = hevc_vectors::sdr(Sdr::MainHd);
    let ten = hevc_vectors::sdr(Sdr::Main10Uhd);
    let ten_hd = hevc_vectors::sdr(Sdr::Main10Hd);
    let pq = hevc_vectors::main10();
    let left = hevc_vectors::left_sited();
    let mismatched = hevc_vectors::main10_with_transfer(1); // BT.2020 primaries and matrix
    for result in [
        hevc::decode(&[sample(&eight[0])], 1).map(drop),
        hevc::decode(&[sample(&ten[0])], 1).map(drop),
        hevc::decode_sdr10(&[sample(&eight[0])], 1).map(drop),
        hevc::decode_sdr10(&[sample(&ten_hd[0])], 1).map(drop),
        hevc::decode_sdr(&[sample(&ten[0])], 1).map(drop),
        hevc::decode_sdr10(&[sample(&pq)], 1).map(drop),
        hevc::decode_sdr10(&[sample(&mismatched)], 1).map(drop),
        hevc::decode_sdr(&[sample(&left)], 1).map(drop),
    ] {
        assert_eq!(result.unwrap_err().kind(), ErrorKind::Unsupported);
    }
}

#[test]
fn truncated_sdr_b_picture_fails_the_whole_group_before_a_clean_restart() {
    let mut broken = hevc_vectors::sdr(Sdr::MainHd);
    let missing = broken.each_ref().map(sample);
    assert_eq!(
        hevc::decode_sdr(&missing[..2], 3)
            .map(drop)
            .unwrap_err()
            .kind(),
        ErrorKind::UnexpectedEof
    );
    broken[2].annex_b.pop();
    let error = hevc::decode_sdr(&broken.each_ref().map(sample), 3)
        .map(drop)
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        ErrorKind::InvalidData | ErrorKind::UnexpectedEof
    ));
    let good = hevc_vectors::sdr(Sdr::MainUhd);
    let frames = hevc::decode_sdr(&good.each_ref().map(sample), 3).unwrap();
    assert_eq!(frames.len(), 3);
    for (i, frame) in frames.iter().enumerate() {
        assert_eq!(frame.pts, TICKS[i]);
        panels([&frame.y, &frame.cb, &frame.cr], 3840, 2160, MAIN[i]);
    }
}
