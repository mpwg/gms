// SPDX-License-Identifier: AGPL-3.0-or-later

//! Synthetic coded inputs, independent expectations in contracts/media/decode-avc.md.

use gms_media::video::{
    avc::decode::{Sample, decode},
    hdr::{Frame8, SdrColor},
};
use h264r_common::{
    frame::{ChromaLocation, FrameView},
    params::sps::Profile,
};
use h264r_encoder::{Encoder, EncoderConfig, Preset, RateControl};
use std::{io, sync::OnceLock};

const TICKS: [i64; 3] = [1_200_000, 1_600_000, 2_000_000];
const COLORS: [[u8; 3]; 3] = [[114, 108, 138], [178, 138, 76], [184, 154, 19]];
type Clip = [Vec<u8>; 3];

fn encode(width: usize, height: usize, location: ChromaLocation) -> Clip {
    encode_as(width, height, location, Profile::ConstrainedBaseline)
}

fn encode_as(width: usize, height: usize, location: ChromaLocation, profile: Profile) -> Clip {
    let mut config = EncoderConfig::new(width as u32, height as u32);
    config.annexb = true;
    config.profile = profile;
    config.color.chroma_location = location;
    config.fps_num = 25;
    config.fps_den = 1;
    config.fixed_frame_rate = true;
    config.num_refs = 1;
    config.b_frames = 0;
    config.threads = 1;
    config.gop_length = 25;
    config.preset = Preset::FastScreen;
    config.rate_control = RateControl::Cqp(12);
    let mut encoder = Encoder::new(config).unwrap();
    let packets = std::array::from_fn(|i| {
        let [y, u, v] = COLORS[i];
        encoder
            .send(
                FrameView::I420 {
                    width: width as u32,
                    height: height as u32,
                    y: &vec![y; width * height],
                    y_stride: width,
                    u: &vec![u; width * height / 4],
                    u_stride: width / 2,
                    v: &vec![v; width * height / 4],
                    v_stride: width / 2,
                },
                TICKS[i],
            )
            .unwrap();
        let packet = encoder.receive().unwrap();
        assert_eq!(packet.pts, TICKS[i]);
        packet.data
    });
    encoder.flush().unwrap();
    assert!(encoder.receive().is_none());
    packets
}

fn full_hd() -> &'static Clip {
    static CLIP: OnceLock<Clip> = OnceLock::new();
    CLIP.get_or_init(|| encode(1920, 1080, ChromaLocation::Center))
}
fn hd() -> &'static Clip {
    static CLIP: OnceLock<Clip> = OnceLock::new();
    CLIP.get_or_init(|| encode(1280, 720, ChromaLocation::Center))
}

fn samples(clip: &Clip) -> [Sample<'_>; 3] {
    std::array::from_fn(|i| Sample {
        annex_b: &clip[i],
        expected_bytes: clip[i].len(),
        pts: TICKS[i],
    })
}

fn check(frame: &Frame8, width: usize, height: usize, index: usize) {
    assert_eq!(
        (frame.width, frame.height, frame.pts, frame.color),
        (width, height, TICKS[index], SdrColor::Bt709Limited)
    );
    for (plane, expected) in [&frame.y, &frame.cb, &frame.cr]
        .into_iter()
        .zip(COLORS[index])
    {
        for &actual in [
            plane.first().unwrap(),
            &plane[plane.len() / 2],
            plane.last().unwrap(),
        ] {
            assert!(
                actual.abs_diff(expected) <= 4,
                "picture {index} expected {expected}, got {actual}"
            );
        }
    }
}

#[test]
fn high_profile_uhd_and_full_hd_seek_independently_across_the_same_marker() {
    use gms_media::video::avc::decode::seek;
    use rust_h264::nal::{parse_annex_b, parse_sps_info};
    for (width, height) in [(1920, 1080), (3840, 2160)] {
        let clip = encode_as(width, height, ChromaLocation::Center, Profile::High);
        let units = parse_annex_b(&clip[0]);
        let header = parse_sps_info(&units[0]).unwrap();
        let sps = h264r_common::params::sps::Sps::parse(&units[0].rbsp).unwrap();
        let pps = h264r_common::params::pps::Pps::parse(&units[1].rbsp, Some(&sps)).unwrap();
        assert!(pps.entropy_coding_mode_flag && pps.transform_8x8_mode_flag);
        assert_eq!(header.profile, 100);
        assert_eq!(
            (header.width as usize, header.height as usize),
            (width, height)
        );
        let group = samples(&clip);
        for (mark, expected) in [(1_600_001, 2), (1_599_999, 1), (0, 0)] {
            let frame = seek(&group, 3, mark).unwrap().unwrap();
            check(&frame, width, height, expected);
        }
        let mut damaged = samples(&clip);
        damaged[2].annex_b = &clip[2][..clip[2].len() / 2];
        assert_eq!(
            decode(&damaged, 3).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}

#[test]
fn idr_replay_selects_the_first_frame_at_or_after_the_mark_in_both_directions() {
    use gms_media::video::avc::decode::seek;
    for (clip, width, height) in [(full_hd(), 1920, 1080), (hd(), 1280, 720)] {
        let samples = samples(clip);
        for (mark, expected) in [
            (1_610_000, 2),
            (1_590_000, 1),
            (1_600_000, 1),
            (1_190_000, 0),
        ] {
            let selected = seek(&samples, 3, mark).unwrap().unwrap();
            check(&selected, width, height, expected);
        }
        assert!(seek(&samples, 3, 2_000_001).unwrap().is_none());
    }
}

#[test]
fn damaged_group_cannot_succeed_partially_or_poison_a_second_clip() {
    let coded = samples(full_hd());
    assert_eq!(
        decode(&coded[..2], 3).map(drop).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    for index in 0..3 {
        let data = &full_hd()[index];
        for length in [data.len() / 2, data.len() - 1] {
            let mut damaged = samples(full_hd());
            damaged[index].annex_b = &data[..length];
            let failure = decode(&damaged, 3)
                .map(drop)
                .expect_err("accepted truncated picture");
            assert_eq!(failure.kind(), io::ErrorKind::UnexpectedEof);
        }
    }
    // Simulate a bad sample table that also reports a short final P picture.
    // This particular truncation loses a CAVLC code detectable by rust_h264.
    let mut broken = samples(full_hd());
    broken[2].expected_bytes -= 1;
    broken[2].annex_b = &full_hd()[2][..broken[2].expected_bytes];
    let failure = decode(&broken, 3)
        .map(drop)
        .expect_err("decoder failure lost");
    assert_eq!(failure.kind(), io::ErrorKind::InvalidData);
    assert!(matches!(
        failure
            .get_ref()
            .and_then(|err| err.downcast_ref::<rust_h264::error::DecodeError>()),
        Some(rust_h264::error::DecodeError::InvalidSyntax(_))
    ));
    let restored = decode(&samples(hd()), 3).unwrap();
    assert_eq!(restored.len(), 3);
    for (i, frame) in restored.iter().enumerate() {
        check(frame, 1280, 720, i);
    }
}

#[test]
fn rejects_noncentered_chroma_instead_of_relabelling_the_output() {
    let wrong = encode(1280, 720, ChromaLocation::Left);
    assert_eq!(
        decode(&samples(&wrong), 3).map(drop).unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
}

#[test]
fn incomplete_groups_and_discontinuous_pictures_do_not_yield_frames() {
    let clip = hd();
    let valid = samples(clip);
    check(&decode(&valid[..1], 1).unwrap()[0], 1280, 720, 0);
    assert!(decode(&[], 0).is_err());
    assert_eq!(
        decode(&valid, 9).map(drop).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    assert!(decode(&valid[1..], 2).is_err());
    assert!(decode(&valid, 2).is_err());
    let mut group = samples(clip);
    group[2].pts = group[1].pts;
    assert!(decode(&group, 3).is_err());
    let mut group = samples(clip);
    group[0].expected_bytes -= 1;
    assert!(decode(&group, 3).is_err());
    let mut group = samples(clip);
    group.swap(1, 2);
    assert!(decode(&group[..2], 2).is_err());
    let mut group = samples(clip);
    group[2].annex_b = &clip[0];
    group[2].expected_bytes = clip[0].len();
    assert!(decode(&group, 3).is_err());
}

#[test]
fn mismatched_chroma_fields_full_range_or_unspecified_colour_are_refused() {
    use h264r_common::{bits::insert_emulation_prevention, params::sps::Sps};
    use rust_h264::nal::parse_annex_b;
    let first = &hd()[0];
    let units = parse_annex_b(first);
    let original = Sps::parse(&units[0].rbsp).unwrap();
    let rest = &first[5 + insert_emulation_prevention(&units[0].rbsp).len()..];
    for edit in [
        |sps: &mut Sps| sps.vui.as_mut().unwrap().chroma_loc = Some((1, 0)),
        |sps: &mut Sps| sps.vui.as_mut().unwrap().chroma_loc = None,
        |sps: &mut Sps| sps.vui.as_mut().unwrap().video_full_range_flag = true,
        |sps: &mut Sps| sps.vui.as_mut().unwrap().transfer_characteristics = 16,
        |sps: &mut Sps| sps.vui.as_mut().unwrap().colour_description_present = false,
        |sps: &mut Sps| sps.constraint_flags &= !0x40,
    ] {
        let mut sps = original.clone();
        edit(&mut sps);
        let mut packet = first[..5].to_vec();
        packet.extend(insert_emulation_prevention(&sps.write_rbsp()));
        packet.extend_from_slice(rest);
        let input = Sample {
            annex_b: &packet,
            expected_bytes: packet.len(),
            pts: TICKS[0],
        };
        assert_eq!(
            decode(&[input], 1).map(drop).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }
}
