// SPDX-License-Identifier: AGPL-3.0-or-later

//! Synthetic panels and predeclared tolerances in contracts/media/avc.md.

use gms_media::video::{
    avc::{Encoded, Profile, Target, encode},
    hdr::{Frame8, SdrColor},
};
use rust_h264::{
    decoder::{Frame, OrderedDecoder},
    nal::{NalUnitType, parse_annex_b, parse_sps_info},
};
use std::io;
use std::sync::OnceLock;

const TARGET: Target = Target {
    width: 1920,
    height: 1080,
    profile: Profile::ConstrainedBaseline,
    fps: 25,
    bitrate_bps: 8_000_000,
};
const TICKS: [i64; 4] = [0, 400_000, 800_000, 1_200_000];
const MARKERS: [usize; 4] = [240, 720, 1200, 1680];

fn panels() -> [Frame8; 4] {
    std::array::from_fn(|i| {
        let mut y = vec![128; 1920 * 1080];
        let mut square = |x: usize, top: usize, value| {
            for row in top..top + 16 {
                let offset = row * 1920 + x;
                y[offset..offset + 16].fill(value);
            }
        };
        for bit in 0..3 {
            let on = (i + 1) & (4 >> bit) != 0;
            square(64 + 32 * bit, 64, if on { 224 } else { 32 });
        }
        square(MARKERS[i], 528, 235);
        Frame8 {
            width: 1920,
            height: 1080,
            pts: TICKS[i],
            color: SdrColor::Bt709Limited,
            y,
            cb: vec![128; 960 * 540],
            cr: vec![128; 960 * 540],
        }
    })
}

// Measure exactly the same bytes that the independent decoder receives.
fn reference_stream() -> &'static Encoded {
    static STREAM: OnceLock<Encoded> = OnceLock::new();
    STREAM.get_or_init(|| encode(&panels(), TARGET).unwrap())
}

fn check_panel(frame: &Frame, index: usize) {
    assert_eq!(
        (frame.width, frame.height, frame.bit_depth),
        (1920, 1080, 8)
    );
    let check = |x: usize, y: usize, expected: u8| {
        let luma = frame.y[1920 * y + x];
        let chroma = 960 * (y / 2) + x / 2;
        assert!(
            luma.abs_diff(expected) <= 12,
            "panel {index} at ({x}, {y}) expected {expected}, got {luma}"
        );
        assert!(frame.u[chroma].abs_diff(128) <= 2);
        assert!(frame.v[chroma].abs_diff(128) <= 2);
    };
    let labels = [[32, 32, 224], [32, 224, 32], [32, 224, 224], [224, 32, 32]];
    for (x, expected) in [72, 104, 136].into_iter().zip(labels[index]) {
        check(x, 72, expected);
    }
    for (position, x) in [248, 728, 1208, 1688].into_iter().enumerate() {
        check(x, 536, if position == index { 235 } else { 128 });
    }
}

#[test]
fn four_annex_b_pictures_keep_their_numbers_positions_and_presentation_times() {
    let encoded = reference_stream();
    assert_eq!(encoded.target, TARGET);
    assert_eq!(encoded.packets.len(), 4);
    let headers = parse_annex_b(&encoded.packets[0].data);
    assert!(
        headers
            .iter()
            .any(|nal| nal.nal_unit_type == NalUnitType::Pps)
    );
    assert!(
        headers
            .iter()
            .any(|nal| nal.nal_unit_type == NalUnitType::Sps)
    );

    let mut decoder = OrderedDecoder::<i64>::new();
    let mut decoded = Vec::new();
    for (packet, expected_pts) in encoded.packets.iter().zip(TICKS) {
        assert_eq!(packet.pts, expected_pts);
        for nal in parse_annex_b(&packet.data) {
            if nal.nal_unit_type == NalUnitType::Sps {
                let sps = parse_sps_info(&nal).unwrap();
                assert_eq!(sps.profile, 66);
                assert_ne!(nal.rbsp[1] & 0x40, 0, "missing constraint_set1_flag");
                assert_eq!((sps.width, sps.height), (1920, 1080));
                assert!(sps.progressive);
                assert_eq!(
                    (sps.chroma_format, sps.bit_depth_luma, sps.bit_depth_chroma),
                    (1, 8, 8)
                );
                assert!(!sps.full_range);
                assert_eq!((sps.primaries, sps.transfer, sps.matrix), (1, 1, 1));
                check_fixed_rate(&nal.rbsp);
            }
            decoded.extend(decoder.decode_nal_with_meta(&nal, packet.pts).unwrap());
        }
    }
    decoded.extend(decoder.flush_with_meta());
    assert_eq!(decoded.len(), 4);
    for (index, (frame, pts)) in decoded.iter().enumerate() {
        assert_eq!(*pts, TICKS[index]);
        check_panel(frame, index);
    }
}

#[test]
fn whole_annex_b_stream_fits_eight_megabits_per_second_over_four_frame_intervals() {
    let encoded = reference_stream();
    assert_eq!(encoded.packets.len(), 4);
    let bytes: usize = encoded.packets.iter().map(|packet| packet.data.len()).sum();
    eprintln!(
        "Annex B measured {bytes} bytes in 160 ms ({} bits/s)",
        bytes * 50
    );
    assert!(bytes <= 160_000, "four frames used {bytes} bytes");
}

#[test]
fn high_ten_is_refused_instead_of_changing_the_requested_profile() {
    let target = Target {
        profile: Profile::High10,
        ..TARGET
    };
    let error = encode(&panels(), target).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
}

// rust_h264's SpsInfo omits timing. Walk the Baseline SPS to the fixed-rate
// fields following H.264 (06/2026) §7.3.2.1.1 and §E.1.1.
struct Bits<'a> {
    data: &'a [u8],
    offset: usize,
}

impl Bits<'_> {
    fn read(&mut self, n: u32) -> u32 {
        let mut value = 0;
        for _ in 0..n {
            let bit = self.data[self.offset / 8] >> (7 - self.offset % 8) & 1;
            value = (value << 1) | u32::from(bit);
            self.offset += 1;
        }
        value
    }

    fn ue(&mut self) -> u32 {
        let mut zeros = 0;
        while self.read(1) == 0 {
            zeros += 1;
            assert!(zeros < 32);
        }
        (1 << zeros) - 1 + self.read(zeros)
    }
}

fn check_fixed_rate(rbsp: &[u8]) {
    let mut bits = Bits {
        data: rbsp,
        offset: 24,
    };
    bits.ue(); // SPS id
    bits.ue(); // log2_max_frame_num_minus4
    match bits.ue() {
        0 => {
            bits.ue();
        }
        1 => {
            bits.read(1);
            bits.ue(); // signed offsets have the same encoded length
            bits.ue();
            for _ in 0..bits.ue() {
                bits.ue();
            }
        }
        2 => {}
        _ => panic!("invalid pic_order_cnt_type"),
    }
    bits.ue(); // max_num_ref_frames
    bits.read(1);
    bits.ue(); // width
    bits.ue(); // height
    assert_eq!(bits.read(1), 1, "expected frame_mbs_only_flag");
    bits.read(1);
    if bits.read(1) == 1 {
        // cropping
        for _ in 0..4 {
            bits.ue();
        }
    }
    assert_eq!(bits.read(1), 1, "missing VUI");
    if bits.read(1) == 1 && bits.read(8) == 255 {
        bits.read(32);
    } // extended SAR
    if bits.read(1) == 1 {
        bits.read(1);
    } // overscan
    assert_eq!(bits.read(1), 1, "missing video signal type");
    bits.read(4); // video format and range
    assert_eq!(bits.read(1), 1, "missing colour description");
    bits.read(24);
    assert_eq!(bits.read(1), 1, "missing centered chroma location");
    assert_eq!((bits.ue(), bits.ue()), (1, 1));
    assert_eq!(bits.read(1), 1, "missing timing information");
    let tick = bits.read(32);
    let time_scale = bits.read(32);
    assert_ne!(tick, 0);
    assert_eq!(u64::from(time_scale), 50 * u64::from(tick));
    assert_eq!(bits.read(1), 1, "expected fixed_frame_rate_flag");
}
