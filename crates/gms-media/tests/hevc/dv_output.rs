// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{dv_input, find, hevc_vectors, mkv, nal, one};
use gms_media::video::{
    Sample,
    dynamic::vision::{Reason, Target, select},
    hevc,
};
use std::io::Cursor;

fn config() -> [u8; 24] {
    let mut record = [0; 24];
    record[..5].copy_from_slice(&[1, 0, 0x10, 0x3d, 0x10]);
    record
}

fn input(annex_b: &[u8]) -> Sample<'_> {
    Sample {
        annex_b,
        expected_bytes: annex_b.len(),
        pts: 0,
    }
}

#[test]
fn hdr10_only_target_gets_the_verified_base_sei_and_picture_without_dolby_signals() {
    let source = dv_input::access_unit();
    let output = select(&config(), input(&source), Target::Hdr10).expect("8.1 fallback");
    let track = mkv::inspect(&mut Cursor::new(&output), 8192)
        .unwrap()
        .tracks
        .remove(0);
    let meta = track.video.unwrap();
    assert_eq!(meta.dolby_vision_profile, None);
    assert_eq!(
        (meta.primaries, meta.transfer, meta.matrix),
        (Some(9), Some(16), Some(9))
    );
    let segment = one(&output, 0x18538067);
    let block = one(one(segment, 0x1f43b675), 0xa3);
    let mut bytes = &block[4..];
    let static_sei = nal(&mut bytes);
    let slice = nal(&mut bytes);
    assert!(bytes.is_empty());
    assert_eq!(
        static_sei,
        &source[find(&source, 39) + 4..find(&source, 20)]
    );
    assert!(slice == &source[find(&source, 20) + 4..find(&source, 62)]);
    let base = super::base_picture(segment, slice);
    assert!(base == hevc_vectors::gray().annex_b);
    let frame = hevc::decode(&[input(&base)], 1).unwrap().pop().unwrap();
    assert_eq!((frame.width, frame.height, frame.pts), (3840, 2160, 0));
    assert!(frame.y.iter().all(|&y| y == 509));
    assert!(frame.cb.iter().chain(&frame.cr).all(|&c| c == 512));
}

#[test]
fn profile_number_alone_cannot_authorize_hdr10_or_sdr() {
    let source = dv_input::access_unit();
    for (profile, id) in [(5, 0), (7, 6), (8, 0), (8, 4), (9, 1)] {
        let mut record = config();
        record[2] = profile << 1;
        record[4] = id << 4;
        for target in [Target::Hdr10, Target::Sdr] {
            let error = select(&record, input(&source), target)
                .map(drop)
                .unwrap_err();
            assert_eq!(
                (error.profile, error.compatibility_id, error.reason),
                (profile, id, Reason::UnverifiedBase)
            );
        }
    }
    assert_eq!(
        select(&config(), input(&source), Target::Sdr)
            .map(drop)
            .unwrap_err()
            .reason,
        Reason::NoSdrConversion
    );
    for (i, mask) in [
        (0, 1),
        (1, 1),
        (3, 1),
        (3, 2),
        (3, 4),
        (3, 8),
        (4, 1),
        (23, 1),
    ] {
        let mut record = config();
        record[i] ^= mask;
        assert!(select(&record, input(&source), Target::Hdr10).is_err());
    }
}

#[test]
fn missing_rpu_damaged_light_metadata_or_invalid_slice_prevents_output() {
    let source = dv_input::access_unit();
    let sei = find(&source, 39);
    let idr = find(&source, 20);
    let rpu = find(&source, 62);
    for pos in [sei + 6, sei + 8, idr - 2, source.len() - 2] {
        let mut damaged = source.clone();
        damaged[pos] ^= 1;
        assert_eq!(
            select(&config(), input(&damaged), Target::Hdr10)
                .map(drop)
                .unwrap_err()
                .reason,
            Reason::InvalidMetadata
        );
    }
    for end in [idr, rpu, rpu + 6, source.len() - 1] {
        assert!(select(&config(), input(&source[..end]), Target::Hdr10).is_err());
    }
    let mut wrong = input(&source);
    wrong.expected_bytes += 1;
    assert!(select(&config(), wrong, Target::Hdr10).is_err());
    let mut wrong = input(&source);
    wrong.pts = 1;
    assert!(select(&config(), wrong, Target::Hdr10).is_err());
    let mut broken = source.clone();
    broken[idr + 6] &= 0x7f;
    assert_eq!(
        select(&config(), input(&broken), Target::Hdr10)
            .map(drop)
            .unwrap_err()
            .reason,
        Reason::InvalidPicture
    );
}

#[test]
fn matroska_signalling_and_picture_must_agree_before_fallback() {
    let source = dv_input::movie();
    let result =
        gms_media::video::dynamic::vision::from_matroska(&mut Cursor::new(&source), Target::Hdr10)
            .unwrap();
    let expected = select(&config(), input(&dv_input::access_unit()), Target::Hdr10).unwrap();
    assert!(result == expected);
    let mut hlg = source;
    let pos = hlg.windows(24).position(|w| w == config()).unwrap();
    hlg[pos + 4] = 0x40; // compatibility 4, profile number still 8
    for target in [Target::Hdr10, Target::Sdr] {
        let refusal =
            gms_media::video::dynamic::vision::from_matroska(&mut Cursor::new(&hlg), target)
                .map(drop)
                .unwrap_err();
        assert_eq!(refusal.kind(), std::io::ErrorKind::Unsupported);
        assert!(refusal.to_string().contains("8.4"));
    }
}

#[test]
fn plausible_container_light_values_cannot_override_the_picture_metadata() {
    let mut movie = dv_input::movie();
    let fall = movie
        .windows(4)
        .position(|w| w == [0x55, 0xbd, 0x81, 100])
        .unwrap();
    movie[fall + 3] = 99;
    let input = mkv::vision::read(&mut Cursor::new(&movie)).expect("structurally valid MaxFALL");
    assert_eq!(input.config, config());
    let error =
        gms_media::video::dynamic::vision::from_matroska(&mut Cursor::new(&movie), Target::Hdr10)
            .map(drop)
            .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}
