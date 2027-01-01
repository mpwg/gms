// SPDX-License-Identifier: AGPL-3.0-or-later

//! H.265 Main and Main 10 pictures generated from independent source panel values.

mod hevc_vectors;

#[path = "hevc/dynamic.rs"]
mod dynamic;
#[path = "hevc/sdr.rs"]
mod sdr;

use gms_media::video::{
    Color, Frame10,
    hevc::{Sample, decode},
};
use hevc_vectors::{Picture, main10, reordered};
use std::io::ErrorKind;

fn sample(p: &Picture) -> Sample<'_> {
    Sample {
        annex_b: &p.annex_b,
        expected_bytes: p.annex_b.len(),
        pts: i64::try_from(p.pts_ns / 100).unwrap(),
    }
}

fn compare(actual: &Frame10, source: &Picture) {
    compare_size(actual, source, 3840, 2160);
}

fn compare_size(actual: &Frame10, source: &Picture, width: usize, height: usize) {
    assert_eq!(
        (actual.width, actual.height, actual.color),
        (width, height, Color::Hdr10)
    );
    assert_eq!(actual.pts, sample(source).pts);
    for (channel, (plane, stride, height)) in [
        (&actual.y, width, height),
        (&actual.cb, width / 2, height / 2),
        (&actual.cr, width / 2, height / 2),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(plane.len(), stride * height);
        for (i, panel) in plane.chunks_exact(stride / 4).enumerate() {
            let expected = source.panels[i % 4][channel];
            assert!(
                panel.iter().all(|&value| value == expected),
                "POC {} plane {channel} row {} panel {} expected {expected}",
                source.poc,
                i / 4,
                i % 4
            );
        }
    }
}

#[test]
fn seek_on_either_side_of_a_b_picture_starts_fresh_at_each_resolution() {
    use gms_media::video::hevc::seek;
    let hd = hevc_vectors::reordered_hd();
    let uhd = reordered();
    for (sequence, width, height, target, index) in [
        (&uhd, 3840, 2160, 1_600_001, 1),
        (&hd, 1920, 1080, 1_599_999, 2),
        (&uhd, 3840, 2160, 1_599_999, 2),
        (&hd, 1920, 1080, 1_600_001, 1),
    ] {
        let frame = seek(&sequence.each_ref().map(sample), 3, target)
            .unwrap()
            .unwrap();
        compare_size(&frame, &sequence[index], width, height);
    }
    assert!(
        seek(&hd.each_ref().map(sample), 3, 2_000_001)
            .unwrap()
            .is_none()
    );
}

#[test]
fn mismatched_container_sample_lengths_fail_even_if_the_picture_decodes() {
    let idr = main10();
    let mut declared = sample(&idr);
    declared.expected_bytes += 1;
    assert!(matches!(decode(&[declared],1),Err(e) if e.kind()==ErrorKind::UnexpectedEof));
    declared.expected_bytes -= 2;
    assert!(matches!(decode(&[declared],1),Err(e) if e.kind()==ErrorKind::InvalidData));
    assert_eq!(decode(&[sample(&idr)], 1).unwrap().len(), 1);
}

#[test]
fn corrupt_hd_group_does_not_affect_a_later_valid_clip() {
    let mut broken = hevc_vectors::reordered_hd();
    broken[2].annex_b.pop();
    assert_eq!(
        decode(&broken.each_ref().map(sample), 3)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidData
    );
    let good = hevc_vectors::reordered_hd();
    let frames = decode(&good.each_ref().map(sample), 3).unwrap();
    for (frame, i) in frames.iter().zip([0, 2, 1]) {
        compare_size(frame, &good[i], 1920, 1080);
    }
}

#[test]
fn three_planes_keep_their_two_low_bits_through_the_entire_uhd_raster() {
    let picture = main10();
    let frames = decode(&[sample(&picture)], 1).unwrap();
    assert_eq!(frames.len(), 1);
    compare(&frames[0], &picture);
}

#[test]
fn a_b_picture_between_two_references_retains_its_own_time_and_color() {
    let sequence = reordered();
    assert_eq!(sequence.each_ref().map(|p| p.poc), [0, 2, 1]);
    let frames = decode(&sequence.each_ref().map(sample), 3).unwrap();
    assert_eq!(frames.len(), 3);
    for (i, frame) in frames.iter().enumerate() {
        assert_eq!(frame.pts, [1_200_000, 1_600_000, 2_000_000][i]);
        compare(frame, &sequence[[0, 2, 1][i]]);
    }
}

#[test]
fn missing_picture_and_truncated_final_slice_never_return_partial_success() {
    let mut idr = main10();
    idr.annex_b.pop();
    assert!(matches!(
        decode(&[sample(&idr)], 1).unwrap_err().kind(),
        ErrorKind::UnexpectedEof | ErrorKind::InvalidData
    ));
    let mut sequence = reordered();
    assert_eq!(
        decode(&sequence.each_ref().map(sample)[..2], 3)
            .unwrap_err()
            .kind(),
        ErrorKind::UnexpectedEof
    );
    sequence[2].annex_b.pop();
    assert!(matches!(
        decode(&sequence.each_ref().map(sample), 3)
            .unwrap_err()
            .kind(),
        ErrorKind::UnexpectedEof | ErrorKind::InvalidData
    ));
}

#[test]
fn rejects_missing_color_evidence_and_inconsistent_presentation_times() {
    let picture = hevc_vectors::main10_with_transfer(2);
    assert_eq!(
        decode(&[sample(&picture)], 1).unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    let mut sequence = reordered();
    sequence[2].pts_ns = sequence[1].pts_ns;
    assert_eq!(
        decode(&sequence.each_ref().map(sample), 3)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidData
    );
}

fn median(plane: &[u8], width: usize, number: usize) -> u8 {
    let size = width / 60;
    let x = (2 * number + 1) * width / 8 - size / 2;
    let y = (plane.len() / width - size) / 2;
    let mut values = Vec::with_capacity(size * size);
    for row in y..y + size {
        let start = row * width + x;
        values.extend_from_slice(&plane[start..start + size]);
    }
    *values.select_nth_unstable(size * size / 2).1
}

#[test]
fn pq_b_picture_and_its_references_reach_the_correct_sdr_output_times() {
    use gms_media::video::{avc, hevc_to_avc};
    use rust_h264::{
        decoder::OrderedDecoder,
        nal::{NalUnitType, parse_annex_b, parse_sps_info},
    };
    let target = avc::Target {
        width: 1920,
        height: 1080,
        fps: 25,
        bitrate_bps: 8_000_000,
        profile: avc::Profile::ConstrainedBaseline,
    };
    let sequence = reordered();
    let encoded = hevc_to_avc(&sequence.each_ref().map(sample), 3, target).unwrap();
    let mut decoder = OrderedDecoder::<i64>::new();
    let mut frames = Vec::new();
    let mut sps_found = false;
    for packet in encoded.packets {
        for nal in parse_annex_b(&packet.data) {
            if nal.nal_unit_type == NalUnitType::Sps {
                let sps = parse_sps_info(&nal).unwrap();
                assert_eq!(
                    (sps.profile, sps.primaries, sps.transfer, sps.matrix),
                    (66, 1, 1, 1)
                );
                assert!(!sps.full_range);
                sps_found = true;
            }
            frames.extend(decoder.decode_nal_with_meta(&nal, packet.pts).unwrap());
        }
    }
    frames.extend(decoder.flush_with_meta());
    assert!(sps_found);
    assert_eq!(frames.len(), 3);
    let panels = [
        [
            [114, 108, 138],
            [114, 109, 137],
            [115, 109, 136],
            [116, 110, 136],
        ],
        [
            [178, 138, 76],
            [176, 139, 72],
            [175, 141, 67],
            [173, 142, 61],
        ],
        [[184, 154, 19]; 4],
    ];
    for (i, (frame, pts)) in frames.iter().enumerate() {
        assert_eq!(
            (frame.width, frame.height, frame.bit_depth),
            (1920, 1080, 8)
        );
        assert_eq!(*pts, [1_200_000, 1_600_000, 2_000_000][i]);
        for (n, expected) in panels[i].into_iter().enumerate() {
            let actual = [
                median(&frame.y, 1920, n),
                median(&frame.u, 960, n),
                median(&frame.v, 960, n),
            ];
            eprintln!("{pts} panel {n}: {actual:?}");
            assert!(
                actual
                    .into_iter()
                    .zip(expected)
                    .all(|(a, b)| a.abs_diff(b) <= 4),
                "expected {expected:?}"
            );
        }
    }
}
