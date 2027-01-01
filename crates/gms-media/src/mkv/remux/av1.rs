// SPDX-License-Identifier: AGPL-3.0-or-later

//! The 4K marker profile. The index reads packet prefixes only. The video
//! decoder separately validates complete AV1 temporal units before playback.

use super::{Codec, Kind, Reader, Sample, Stream, invalid, on_track, open, set_once};
use std::{
    io::{self, Read, Seek},
    ops::Range,
};

/// Index independent 3840×2160 AV1 pictures and mono or stereo 48 kHz Opus.
/// Require both tracks to span the declared duration without gaps.
pub fn av1_opus<R: Read + Seek>(
    source: &mut R,
    video: u64,
    audio: u64,
) -> io::Result<(Vec<Sample>, Vec<Sample>)> {
    let pair = open(source, video, audio, [Codec::Av1, Codec::Opus])?;
    let duration_ns = pair
        .duration_ticks
        .ok_or_else(|| invalid("missing Matroska Duration"))?
        * pair.scale as f64;
    // AV1-ISOBMFF §2.3. Main, level index 31, 8-bit 4:2:0, no config OBUs.
    // The container supplies explicit chroma siting for position code zero.
    if pair.picture.track.kind != Kind::Video
        || pair.picture.track.codec.as_deref() != Some("V_AV1")
        || pair.picture.track.video.is_none()
        || pair.picture.duration_ns != 40_000_000
        || pair.picture.private != [0x81, 0x1f, 0x0c, 0]
    {
        return Err(on_track(video, invalid("expected 25 fps AV1 Main video")));
    }
    // RFC 7845 §5.1. Family 0 has exactly one mono or stereo stream.
    // Require pre-skip and gain zero, and the same output count as Matroska.
    let Some(crate::Audio {
        channels: Some(channels @ (1 | 2)),
        sample_rate: Some(48_000),
    }) = pair.sound.track.audio
    else {
        return Err(on_track(
            audio,
            invalid("expected 48 kHz mono or stereo Opus audio"),
        ));
    };
    let mut head = *b"OpusHead\x01\x00\x00\x00\x80\xbb\x00\x00\x00\x00\x00";
    head[9] = channels as u8;
    if pair.sound.track.kind != Kind::Audio
        || pair.sound.track.codec.as_deref() != Some("A_OPUS")
        || pair.sound.duration_ns != 20_000_000
        || pair.sound.private != head
    {
        return Err(on_track(audio, invalid("inconsistent Opus track settings")));
    }
    let (picture, sound) = pair.collect()?;
    for stream in [&picture, &sound] {
        if stream.samples[0].time_ns != 0
            || duration_ns != (stream.duration_ns * stream.samples.len() as u64) as f64
        {
            return Err(on_track(
                stream.track.number,
                invalid("track does not span Matroska Duration"),
            ));
        }
    }
    Ok((picture.samples, sound.samples))
}

pub(super) fn presentation<R: Read + Seek>(
    input: &mut Reader<'_, R>,
    mut fields: Range<u64>,
) -> io::Result<()> {
    let mut width = None;
    let mut height = None;
    let mut colour = None;
    while let Some(field) = input.next(&mut fields)? {
        match field.id {
            0xb0 => set_once(&mut width, input.uint(&field)?)?,
            0xba => set_once(&mut height, input.uint(&field)?)?,
            0x55b0 => set_once(&mut colour, field.data)?,
            0xec | 0xbf => (),
            _ => return Err(invalid("unsupported AV1 presentation transform")),
        }
    }
    if (width, height) != (Some(3840), Some(2160)) {
        return Err(invalid("expected 3840x2160 AV1 video"));
    }
    let mut colour = colour.ok_or_else(|| invalid("missing AV1 Colour"))?;
    // RFC 9559 §5.1.4.1.28, Tables 13 and 14. Explicit half-sample offsets
    // along both axes, BT.709 matrix/transfer/primaries and limited range.
    let mut required = vec![
        (0x55b1, 1),
        (0x55b2, 8),
        (0x55b7, 2),
        (0x55b8, 2),
        (0x55b9, 1),
        (0x55ba, 1),
        (0x55bb, 1),
    ];
    while let Some(field) = input.next(&mut colour)? {
        if matches!(field.id, 0xec | 0xbf) {
            continue;
        }
        let actual = (field.id, input.uint(&field)?);
        let i = required
            .iter()
            .position(|v| *v == actual)
            .ok_or_else(|| invalid("unexpected AV1 Colour setting"))?;
        required.swap_remove(i);
    }
    if !required.is_empty() {
        return Err(invalid("incomplete AV1 Colour"));
    }
    Ok(())
}

pub(super) fn check_sample<R: Read + Seek>(
    input: &mut Reader<'_, R>,
    stream: &Stream,
    size: u32,
    keyframe: bool,
) -> io::Result<()> {
    if !keyframe {
        return Err(invalid("expected independent AV1 or Opus packet"));
    }
    if stream.codec == Codec::Av1 {
        if !(8..=4 * 1024 * 1024).contains(&size) {
            return Err(invalid("invalid AV1 temporal unit size"));
        }
        let mut prefix = [0; 5];
        input.read(&mut prefix)?;
        // Empty temporal delimiter, sized sequence header and Main profile.
        if prefix[..3] != [0x12, 0, 0x0a]
            || !(1..128).contains(&prefix[3])
            || u32::from(prefix[3]) + 7 > size
            || prefix[4] >> 5 != 0
        {
            return Err(invalid("expected AV1 Main sequence header"));
        }
    } else {
        let mut toc = [0];
        input.read(&mut toc)?;
        // RFC 6716 §§3.1–3.2. One fullband 20 ms frame, code 0.
        // This copy profile requires a constant coded channel count.
        let channels = stream.track.audio.as_ref().and_then(|a| a.channels);
        if !(2..=1276).contains(&size)
            || !matches!((channels, toc[0]), (Some(1), 0xf8) | (Some(2), 0xfc))
        {
            return Err(invalid("expected one matching 20 ms Opus frame"));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/av1_mkv/mod.rs"]
mod fixture;

#[cfg(test)]
mod tests {
    use super::{
        av1_opus,
        fixture::{movie, stereo_movie},
    };
    use crate::mkv::remux::index;
    use std::io::{self, Cursor};

    #[test]
    fn indexes_exact_av1_and_opus_bytes_on_the_shared_timeline() {
        check_index(movie(), &[0xf8, 0xff, 0xfe]);
    }

    #[test]
    fn indexes_exact_stereo_opus_packets_on_the_av1_timeline() {
        check_index(stereo_movie(), &[0xfc, 0xff, 0xfe]);
    }

    fn check_index(bytes: Vec<u8>, packet: &[u8]) {
        let pictures: [&[u8]; 3] = [
            include_bytes!("../../../../../contracts/media/av1/0.obu"),
            include_bytes!("../../../../../contracts/media/av1/1.obu"),
            include_bytes!("../../../../../contracts/media/av1/2.obu"),
        ];
        let mut reader = Cursor::new(&bytes);
        let (video, audio) = av1_opus(&mut reader, 1, 2).unwrap();
        assert_eq!((video.len(), audio.len()), (3, 6));
        for (samples, times, duration, expected) in [
            (&video, &[0, 40, 80][..], 40, &pictures[..]),
            (&audio, &[0, 20, 40, 60, 80, 100][..], 20, &[packet; 6][..]),
        ] {
            for ((sample, time), payload) in samples.iter().zip(times).zip(expected) {
                assert_eq!(
                    (sample.time_ns, sample.duration_ns, sample.keyframe),
                    (time * 1_000_000, duration * 1_000_000, true)
                );
                let offset = sample.offset as usize;
                assert_eq!(&bytes[offset..offset + sample.size as usize], *payload);
            }
        }
        assert!(index(&mut reader, 1, 2).is_err());
        for (v, a) in [(1, 3), (2, 1), (3, 2), (1, 1), (1, 9)] {
            assert!(av1_opus(&mut reader, v, a).is_err());
        }
    }

    #[test]
    fn channel_counts_and_every_packet_must_match_the_selected_profile() {
        for (original, channels, toc, wrong_toc) in
            [(movie(), 1, 0xf8, 0xfc), (stereo_movie(), 2, 0xfc, 0xf8)]
        {
            for (pattern, offset, wrong) in [
                (b"OpusHead".as_slice(), 9, 3 - channels),
                (&[0x9f, 0x81, channels], 2, 3 - channels),
                (&[0x82, 0, 20, 0x80, toc], 4, wrong_toc),
                (&[0x82, 0, 20, 0x80, toc], 4, toc | 1),
                (&[0x82, 0, 20, 0x80, toc], 4, toc ^ 8),
                (&[0x82, 0, 20, 0x80, toc], 2, 19),
            ] {
                let mut data = original.clone();
                let at = data
                    .windows(pattern.len())
                    .rposition(|w| w == pattern)
                    .unwrap();
                data[at + offset] = wrong;
                let err = av1_opus(&mut Cursor::new(data), 1, 2).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert!(err.to_string().contains("track 2"), "{err}");
            }
        }
    }

    fn reject(find: &[u8], position: usize, value: u8) {
        let mut data = movie();
        let pos = data.windows(find.len()).position(|w| w == find).unwrap() + position;
        assert_ne!(data[pos], value);
        data[pos] = value;
        let err = av1_opus(&mut Cursor::new(data), 1, 2).unwrap_err();
        assert_eq!(
            err.kind(),
            io::ErrorKind::InvalidData,
            "accepted mutation of {find:x?}"
        );
    }

    #[test]
    fn both_explicit_centered_axes_and_every_bt709_field_are_required() {
        for (id, original, wrong) in [
            (0xb1, 1, 9),
            (0xb2, 8, 10),
            (0xb7, 2, 1),
            (0xb8, 2, 1),
            (0xb9, 1, 2),
            (0xba, 1, 16),
            (0xbb, 1, 9),
        ] {
            reject(&[0x55, id, 0x81, original], 3, wrong);
            // Replace this element with Void of equal size so the header
            // remains structurally valid with a single field absent.
            let mut data = movie();
            let at = data
                .windows(4)
                .position(|w| w == [0x55, id, 0x81, original])
                .unwrap();
            data[at..at + 4].copy_from_slice(&[0xec, 0x82, 0, 0]);
            assert!(av1_opus(&mut Cursor::new(data), 1, 2).is_err());
        }
        reject(&[0x55, 0xb7, 0x81, 2], 1, 0xb8); // missing horizontal, duplicate vertical
        reject(&[0x55, 0xb8, 0x81, 2], 1, 0xb7);
        reject(&[0x55, 0xb0], 0, 0x54); // display transform
        reject(&[0xb0, 0x82, 0x0f, 0], 3, 1);
        reject(&[0xba, 0x82, 0x08, 0x70], 3, 0);
    }

    #[test]
    fn refuses_unsupported_configs_delay_and_preroll() {
        reject(b"V_AV1", 4, b'2');
        reject(b"A_OPUS", 5, b'X');
        for (index, value) in [(0, 1), (1, 0x3f), (2, 0x4c), (3, 0x10)] {
            reject(&[0x81, 0x1f, 0x0c, 0], index, value);
        }
        for (index, value) in [(0, 0), (8, 2), (9, 2), (10, 1), (12, 0), (16, 1), (18, 1)] {
            reject(b"OpusHead", index, value);
        }
        reject(&[0x56, 0xaa, 0x81, 0], 3, 1);
        reject(&[0x56, 0xaa, 0x81, 0], 1, 0xab);
        reject(&[0x56, 0xbb, 0x84], 1, 0xbc);
        reject(&80_000_000u32.to_be_bytes(), 3, 1);
        reject(&[0x9f, 0x81, 1], 2, 2);
        reject(&48_000f64.to_be_bytes(), 1, 0);
    }

    #[test]
    fn rejects_lacing_non_keyframes_bad_payload_prefix_and_incomplete_timing() {
        reject(&[0x81, 0, 0, 0x80, 0x12, 0, 0x0a], 3, 0x82);
        reject(&[0x81, 0, 0, 0x80, 0x12, 0, 0x0a], 4, 0);
        reject(&[0x81, 0, 0, 0x80, 0x12, 0, 0x0a], 8, 0x20); // High profile
        reject(&[0x82, 0, 20, 0x80, 0xf8], 3, 0);
        reject(&[0x82, 0, 20, 0x80, 0xf8], 4, 0xf0);
        reject(&[0x82, 0, 20, 0x80, 0xf8], 2, 21);
        reject(&[0xe7, 0x81, 40], 2, 41);
        reject(&40_000_000u32.to_be_bytes(), 3, 1);
        reject(&20_000_000u32.to_be_bytes(), 3, 1);
        reject(&[0x44, 0x89, 0x88], 1, 0x8a);
        reject(&120f64.to_be_bytes(), 1, 0x5d);
    }
}
