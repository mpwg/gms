// SPDX-License-Identifier: AGPL-3.0-or-later

//! Byte ranges for selected Matroska tracks (RFC 9559 §§10–11).
//! Preserve the shared timeline. No frame decoding or timestamp correction.

use std::{
    io::{self, Read, Seek, SeekFrom},
    ops::Range,
};

use super::{CLUSTER, Element, INFO, Reader, TRACKS, invalid, segment, set_once};
use crate::{
    Kind, Track,
    remux::{MAX_SAMPLE_BYTES, Sample, Tracks},
};

mod av1;
pub use av1::av1_opus;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Codec {
    Avc,
    Aac,
    Av1,
    Opus,
}

struct Stream {
    codec: Codec,
    track: Track,
    private: Vec<u8>,
    duration_ns: u64,
    samples: Vec<Sample>,
}

fn on_track(number: u64, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("Matroska track {number}: {error}"))
}

/// Index one pair of enabled, constant-duration tracks in decode order.
/// The EBML reader bounds the scan to 16 MiB and 262,144 elements, including
/// one SimpleBlock per sample. Seek over the rest of each compressed frame.
pub(crate) fn index<R: Read + Seek>(source: &mut R, video: u64, audio: u64) -> io::Result<Tracks> {
    let pair = open(source, video, audio, [Codec::Avc, Codec::Aac])?;
    let (width, height) = pair.picture.avc().map_err(|e| on_track(video, e))?;
    let (sample_rate, channels) = pair.sound.aac().map_err(|e| on_track(audio, e))?;
    let (picture, sound) = pair.collect()?;
    Ok(Tracks {
        width,
        height,
        avcc: picture.private,
        sample_rate,
        channels,
        asc: sound.private,
        video: picture.samples,
        audio: sound.samples,
    })
}

struct Pair<'a, R> {
    input: Reader<'a, R>,
    scale: u64,
    duration_ticks: Option<f64>,
    clusters: Vec<Range<u64>>,
    picture: Stream,
    sound: Stream,
}

fn open<R: Read + Seek>(
    source: &mut R,
    video: u64,
    audio: u64,
    [video_codec, audio_codec]: [Codec; 2],
) -> io::Result<Pair<'_, R>> {
    if video == audio {
        return Err(on_track(video, invalid("expected distinct tracks")));
    }
    let mut file = 0..source.seek(SeekFrom::End(0))?;
    source.rewind()?;
    let mut input = Reader::new(source, 16 * 1024 * 1024);
    let mut segment = segment(&mut input, &mut file)?;
    if !file.is_empty() {
        return Err(invalid("expected one Matroska segment"));
    }
    let mut scale = None;
    let mut duration_ticks = None;
    let mut entries = None;
    let mut clusters = Vec::new();
    while let Some(mut item) = input.next(&mut segment.data)? {
        match item.id {
            INFO => {
                while let Some(field) = input.next(&mut item.data)? {
                    if field.id == 0x2ad7b1 {
                        set_once(&mut scale, input.uint(&field)?)?;
                    } else if field.id == 0x4489 && video_codec == Codec::Av1 {
                        set_once(&mut duration_ticks, input.float(&field)?)?;
                    }
                }
            }
            TRACKS => set_once(&mut entries, item.data)?,
            CLUSTER => clusters.push(item.data),
            _ => (),
        }
    }
    let scale = scale.unwrap_or(1_000_000);
    if scale == 0 {
        return Err(invalid("zero Matroska TimestampScale"));
    }
    let entries = entries.ok_or_else(|| invalid("missing Matroska tracks"))?;
    let picture = input
        .remux_track(entries.clone(), video, video_codec)
        .map_err(|e| on_track(video, e))?;
    let sound = input
        .remux_track(entries, audio, audio_codec)
        .map_err(|e| on_track(audio, e))?;
    Ok(Pair {
        input,
        scale,
        duration_ticks,
        clusters,
        picture,
        sound,
    })
}

impl<R: Read + Seek> Pair<'_, R> {
    fn collect(mut self) -> io::Result<(Stream, Stream)> {
        for cluster in self.clusters {
            self.input
                .remux_cluster(cluster, self.scale, &mut self.picture, &mut self.sound)?;
        }
        for stream in [&self.picture, &self.sound] {
            if stream.samples.is_empty() {
                return Err(on_track(stream.track.number, invalid("missing samples")));
            }
        }
        Ok((self.picture, self.sound))
    }
}

impl<R: Read + Seek> Reader<'_, R> {
    fn remux_track(
        &mut self,
        mut entries: Range<u64>,
        number: u64,
        codec: Codec,
    ) -> io::Result<Stream> {
        let mut selected = None;
        while let Some(entry) = self.next(&mut entries)? {
            if entry.id != 0xae {
                continue;
            }
            let mut fields = entry.data.clone();
            let mut id = None;
            while let Some(field) = self.next(&mut fields)? {
                if field.id == 0xd7 {
                    set_once(&mut id, self.uint(&field)?)?;
                }
            }
            if id == Some(number) {
                set_once(&mut selected, entry.data)?;
            }
        }
        let mut entry = selected.ok_or_else(|| invalid("missing TrackEntry"))?;
        let track = self.track(entry.clone())?;
        if track.enabled != Some(true) {
            return Err(invalid("disabled track"));
        }
        let mut duration = None;
        let mut private = None;
        let mut delay = None;
        let mut preroll = None;
        while let Some(field) = self.next(&mut entry)? {
            match field.id {
                0x23e383 => set_once(&mut duration, self.uint(&field)?)?,
                0x63a2 => {
                    if field.len() > 128 * 1024 {
                        return Err(invalid("oversized CodecPrivate"));
                    }
                    let mut data = vec![0; field.len() as usize];
                    self.read(&mut data)?;
                    set_once(&mut private, data)?;
                }
                0x23314f if self.float(&field)? != 1.0 => {
                    return Err(invalid("unsupported track time scale"));
                }
                0x56aa if codec == Codec::Opus => set_once(&mut delay, self.uint(&field)?)?,
                0x56bb if codec == Codec::Opus => set_once(&mut preroll, self.uint(&field)?)?,
                0x56aa | 0x56bb if self.uint(&field)? != 0 => {
                    return Err(invalid("unsupported codec delay or preroll"));
                }
                0x537f | 0x6d80 | 0xe2 | 0x41e4 => {
                    return Err(invalid("unsupported track transformation"));
                }
                0xe0 if codec == Codec::Av1 => av1::presentation(self, field.data)?,
                0xe0 if codec == Codec::Opus => {
                    return Err(invalid("unexpected Opus video settings"));
                }
                0xe1 if codec == Codec::Av1 => {
                    return Err(invalid("unexpected AV1 audio settings"));
                }
                // This profile carries the pixel dimensions, sampling rate and
                // channel count. Other display or output parameters would be lost.
                0xe0 | 0xe1 => {
                    let mut children = field.data;
                    while let Some(item) = self.next(&mut children)? {
                        match (field.id, item.id) {
                            (_, 0xec | 0xbf) | (0xe0, 0xb0 | 0xba) | (0xe1, 0xb5 | 0x9f) => (),
                            _ => return Err(invalid("unsupported track presentation settings")),
                        }
                    }
                }
                _ => (),
            }
        }
        if codec == Codec::Opus && (delay != Some(0) || preroll != Some(80_000_000)) {
            return Err(invalid("expected zero Opus delay and 80 ms preroll"));
        }
        Ok(Stream {
            codec,
            track,
            private: private.ok_or_else(|| invalid("missing CodecPrivate"))?,
            duration_ns: duration
                .filter(|&d| d > 0)
                .ok_or_else(|| invalid("missing or zero DefaultDuration"))?,
            samples: Vec::new(),
        })
    }

    fn remux_cluster(
        &mut self,
        mut cluster: Range<u64>,
        scale: u64,
        video: &mut Stream,
        audio: &mut Stream,
    ) -> io::Result<()> {
        let mut timestamp = None;
        while let Some(mut field) = self.next(&mut cluster)? {
            match field.id {
                0xe7 => set_once(&mut timestamp, self.uint(&field)?)?,
                0xa3 => self.remux_block(field, timestamp, scale, video, audio)?,
                0xa0 => {
                    // Skip unrelated BlockGroups (for instance subtitles).
                    while let Some(part) = self.next(&mut field.data)? {
                        if part.id == 0xa1 {
                            self.remux_block(part, timestamp, scale, video, audio)?;
                        }
                    }
                }
                0xaf | CLUSTER => return Err(invalid("unsupported cluster content")),
                _ => (),
            }
        }
        Ok(())
    }

    fn remux_block(
        &mut self,
        field: Element,
        base: Option<u64>,
        scale: u64,
        video: &mut Stream,
        audio: &mut Stream,
    ) -> io::Result<()> {
        let (encoded, marker) = self.vint(field.data.end, 8)?;
        let number = encoded - marker;
        let stream = if number == video.track.number {
            video
        } else if number == audio.track.number {
            audio
        } else {
            return Ok(());
        };
        if field.id != 0xa3 {
            return Err(on_track(number, invalid("unsupported BlockGroup")));
        }
        let width = u64::from(marker.trailing_zeros() / 7);
        stream
            .push(self, field, width, base, scale)
            .map_err(|e| on_track(number, e))
    }
}

impl Stream {
    fn push<R: Read + Seek>(
        &mut self,
        input: &mut Reader<'_, R>,
        field: Element,
        width: u64,
        base: Option<u64>,
        scale: u64,
    ) -> io::Result<()> {
        let size = field
            .len()
            .checked_sub(width + 3)
            .filter(|&n| (1..=u64::from(MAX_SAMPLE_BYTES)).contains(&n))
            .ok_or_else(|| invalid("invalid sample size"))? as u32;
        let mut header = [0; 3];
        input.read(&mut header)?;
        let [hi, lo, flags] = header;
        if flags & !0x80 != 0 {
            return Err(invalid("unsupported SimpleBlock flags or lacing"));
        }
        let keyframe = flags == 0x80;
        let time_ns = base
            .and_then(|ticks| ticks.checked_add_signed(i64::from(i16::from_be_bytes([hi, lo]))))
            .and_then(|ticks| ticks.checked_mul(scale))
            .filter(|ns| ns.checked_add(self.duration_ns).is_some())
            .ok_or_else(|| invalid("missing or invalid block timestamp"))?;
        match self.samples.last() {
            Some(prev) if prev.time_ns + prev.duration_ns != time_ns => {
                return Err(invalid("reordered or discontinuous samples"));
            }
            None if !keyframe => return Err(invalid("missing initial keyframe")),
            _ => (),
        }
        if matches!(self.codec, Codec::Av1 | Codec::Opus) {
            av1::check_sample(input, self.codec, size, keyframe)?;
        } else if self.codec == Codec::Avc {
            if size < 7 {
                return Err(invalid("short AVC sample"));
            }
            let mut prefix = [0; 7];
            input.read(&mut prefix)?;
            check_slice(prefix, size, keyframe)?;
        } else {
            let mut first = [0];
            input.read(&mut first)?;
            // raw_data_block starts with ID_SCE for mono or ID_CPE for stereo.
            let channels = self.track.audio.as_ref().and_then(|a| a.channels);
            if !keyframe
                || size < 4
                || !matches!((channels, first[0] >> 5), (Some(1), 0) | (Some(2), 1))
            {
                return Err(invalid("expected independent raw AAC channel data"));
            }
        }
        self.samples.push(Sample {
            offset: field.data.end - u64::from(size),
            size,
            time_ns,
            duration_ns: self.duration_ns,
            keyframe,
        });
        Ok(())
    }

    // ISO/IEC 14496-15:2024, AVCDecoderConfigurationRecord. One Baseline
    // SPS/PPS pair and four-byte NAL lengths. ITU-T H.264 (08/2024) §7.3.2
    // ue(v) values 0, 0, 2 select SPS 0, four-bit frame_num, POC type 2.
    fn avc(&self) -> io::Result<(u16, u16)> {
        let Some(video) = self.track.video.as_ref().filter(|_| {
            self.track.kind == Kind::Video && self.track.codec.as_deref() == Some("V_MPEG4/ISO/AVC")
        }) else {
            return Err(invalid("expected AVC video"));
        };
        let [1, 66, _, _, 0xff, 0xe1, hi, lo, sets @ ..] = self.private.as_slice() else {
            return Err(invalid("unsupported AVC configuration"));
        };
        let (sps, rest) = sets
            .split_at_checked(usize::from(u16::from_be_bytes([*hi, *lo])))
            .ok_or_else(|| invalid("truncated AVC SPS"))?;
        if sps.len() < 7
            || sps[0] != 0x67
            || sps[1..4] != self.private[1..4]
            || sps[4] >> 3 != 0b11011
        {
            return Err(invalid("unsupported AVC sequence or picture order"));
        }
        let [1, hi, lo, pps @ ..] = rest else {
            return Err(invalid("missing AVC PPS"));
        };
        if pps.len() != usize::from(u16::from_be_bytes([*hi, *lo]))
            || pps.len() < 4
            || pps[0] != 0x68
            || pps[1] >> 6 != 0b11
        {
            return Err(invalid("unsupported AVC picture parameters"));
        }
        let dimension = |value: Option<u32>| {
            value
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| invalid("invalid video dimensions"))
        };
        Ok((dimension(video.width)?, dimension(video.height)?))
    }

    // ISO/IEC 14496-3:2019. AAC-LC, 1024 samples, no extensions or delay.
    fn aac(&self) -> io::Result<(u32, u16)> {
        let Some(audio) = self
            .track
            .audio
            .as_ref()
            .filter(|_| self.track.codec.as_deref() == Some("A_AAC"))
        else {
            return Err(invalid("expected AAC audio"));
        };
        let [hi, lo] = self.private.as_slice() else {
            return Err(invalid("unsupported AudioSpecificConfig"));
        };
        let config = u16::from_be_bytes([*hi, *lo]);
        let channels = (config >> 3) & 15;
        const RATES: [u32; 13] = [
            96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
            8_000, 7_350,
        ];
        let rate = *RATES
            .get(usize::from((config >> 7) & 15))
            .ok_or_else(|| invalid("invalid AAC sampling index"))?;
        if config >> 11 != 2
            || config & 7 != 0
            || !(1..=2).contains(&channels)
            || audio.channels != Some(u32::from(channels))
            || audio.sample_rate != Some(rate)
            || self.duration_ns.checked_mul(u64::from(rate)) != Some(1024 * 1_000_000_000)
        {
            return Err(invalid("unsupported or inconsistent AAC-LC settings"));
        }
        Ok((rate, channels))
    }
}

fn check_slice(prefix: [u8; 7], size: u32, keyframe: bool) -> io::Result<()> {
    let [a, b, c, d, nal, hi, lo] = prefix;
    // ITU-T H.264 §7.3.3: first_mb_in_slice = 0, slice_type I (2 or 7)
    // or P (0 or 5), pic_parameter_set_id = 0. One slice per sample.
    let bits = u16::from_be_bytes([hi, lo]);
    let valid = if keyframe {
        // The four frame_num bits immediately after the PPS ID must be zero.
        nal == 0x65 && (bits >> 7 == 0b101110000 || bits >> 3 == 0b1000100010000)
    } else {
        nal == 0x41 && (bits >> 13 == 0b111 || bits >> 9 == 0b1001101)
    };
    if !valid || u32::from_be_bytes([a, b, c, d]) != size - 4 {
        return Err(invalid("expected one length-prefixed AVC IDR or P slice"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // RFC 9559 §§10–11, Matroska codec mappings V_MPEG4/ISO/AVC and
    // A_AAC. Synthetic slice headers exercise indexing, not decoding.
    const AVCC: &[u8] = &[
        1, 66, 192, 13, 255, 225, 0, 7, 0x67, 66, 192, 13, 0xda, 0x25, 0x90, 1, 0, 4, 0x68, 0xce,
        0x3c, 0x80,
    ];
    const IDR: &[u8] = &[0, 0, 0, 4, 0x65, 0xb8, 0x40, 0x80];
    const P: &[u8] = &[0, 0, 0, 4, 0x41, 0xe2, 0x28, 0xb0];
    const AUDIO: &[u8] = &[0, 200, 0, 7];

    fn element(id: u32, data: impl AsRef<[u8]>) -> Vec<u8> {
        let data = data.as_ref();
        let mut bytes = id.to_be_bytes()[id.leading_zeros() as usize / 8..].to_vec();
        assert!(data.len() < 0x0fff_ffff);
        bytes.extend((0x1000_0000 | data.len() as u32).to_be_bytes());
        bytes.extend(data);
        bytes
    }

    fn entry(
        number: u8,
        kind: u8,
        codec: &str,
        private: &[u8],
        ns: u32,
        settings: Vec<u8>,
    ) -> Vec<u8> {
        element(
            0xae,
            [
                element(0xd7, [number]),
                element(0x73c5, [number]),
                element(0x83, [kind]),
                element(0x86, codec),
                element(0x63a2, private),
                element(0x23e383, ns.to_be_bytes()),
                settings,
            ]
            .concat(),
        )
    }

    fn block(number: u8, offset: i16, flags: u8, data: &[u8]) -> Vec<u8> {
        let [hi, lo] = offset.to_be_bytes();
        element(0xa3, [&[0x80 | number, hi, lo, flags], data].concat())
    }

    fn movie() -> Vec<u8> {
        with_picture_fields(vec![])
    }

    fn with_picture_fields(extra: Vec<u8>) -> Vec<u8> {
        with_settings(extra, 32_000.0, vec![], AUDIO)
    }

    fn with_settings(extra: Vec<u8>, rate: f64, options: Vec<u8>, last: &[u8]) -> Vec<u8> {
        let video = element(
            0xe0,
            [element(0xb0, [32]), element(0xba, [32]), extra].concat(),
        );
        let audio = element(
            0xe1,
            [
                element(0xb5, rate.to_be_bytes()),
                element(0x9f, [1]),
                options,
            ]
            .concat(),
        );
        let tracks = element(
            0x1654ae6b,
            [
                entry(1, 1, "V_MPEG4/ISO/AVC", AVCC, 1_000_000_000, video),
                entry(2, 2, "A_AAC", &[0x12, 0x88], 32_000_000, audio.clone()),
                entry(3, 2, "A_AAC", &[0x12, 0x88], 32_000_000, audio),
            ]
            .concat(),
        );
        let cluster = element(
            0x1f43b675,
            [
                element(0xe7, [20]),
                block(1, -20, 0x80, IDR),
                block(2, -20, 0x80, &[0, 198, 0, 7]),
                block(1, 1980, 0, P),
                block(3, 1980, 0x80, AUDIO),
                block(3, 2044, 0x80, last),
            ]
            .concat(),
        );
        let info = element(0x1549a966, element(0x2ad7b1, 500_000u64.to_be_bytes()));
        [
            element(0x1a45dfa3, element(0x4282, "matroska")),
            element(0x18538067, [info, tracks, cluster].concat()),
        ]
        .concat()
    }

    #[test]
    fn selected_payloads_keep_their_shared_origin_and_exclude_block_headers() {
        let file = movie();
        let mut input = Cursor::new(&file);
        let tracks = index(&mut input, 1, 3).unwrap();
        assert_eq!((tracks.width, tracks.height), (32, 32));
        assert_eq!(tracks.avcc, AVCC);
        assert_eq!((tracks.sample_rate, tracks.channels), (32_000, 1));
        assert_eq!(tracks.asc, [0x12, 0x88]);
        assert_eq!((tracks.video.len(), tracks.audio.len()), (2, 2));
        for (sample, time, duration, keyframe, data) in [
            (&tracks.video[0], 0, 1_000_000_000, true, IDR),
            (&tracks.video[1], 1_000_000_000, 1_000_000_000, false, P),
            (&tracks.audio[0], 1_000_000_000, 32_000_000, true, AUDIO),
            (&tracks.audio[1], 1_032_000_000, 32_000_000, true, AUDIO),
        ] {
            assert_eq!(
                (sample.time_ns, sample.duration_ns, sample.keyframe),
                (time, duration, keyframe)
            );
            let start = sample.offset as usize;
            assert_eq!(&file[start..start + sample.size as usize], data);
        }
        let alternative = index(&mut input, 1, 2).unwrap();
        assert_eq!(alternative.video, tracks.video);
        assert_eq!(alternative.audio.len(), 1);
        assert_eq!(alternative.audio[0].time_ns, 0);
    }

    fn changed(pattern: &[u8], position: usize, byte: u8) -> Vec<u8> {
        let mut bytes = movie();
        let start = bytes
            .windows(pattern.len())
            .rposition(|v| v == pattern)
            .unwrap();
        bytes[start + position] = byte;
        bytes
    }

    fn rejected(bytes: Vec<u8>, audio: u64, number: u64) {
        let err = index(&mut Cursor::new(bytes), 1, audio).unwrap_err();
        assert!(
            err.to_string().contains(&format!("track {number}")),
            "{err}"
        );
    }

    #[test]
    fn invalid_track_settings_fail_only_when_selected() {
        rejected(movie(), 9, 9);
        rejected(movie(), 1, 1);
        for bytes in [
            changed(b"A_AAC", 4, b'X'),
            changed(&[0x12, 0x88], 0, 0x0a),       // AAC Main
            changed(&[0x12, 0x88], 1, 0x90),       // wrong channel count
            changed(&[0x23, 0xe3, 0x83], 2, 0x84), // missing duration
            changed(&32_000_000u32.to_be_bytes(), 3, 1),
            changed(&[0x83, 0x07, 0xfc, 0x80], 3, 0x82), // lacing
            changed(&[0x83, 0x07, 0xfc, 0x80], 2, 0xfb), // timestamp overlap
            changed(AUDIO, 0, 0xff),                     // not raw AAC
            changed(AUDIO, 0, 0x20),                     // channel pair in a mono track
        ] {
            index(&mut Cursor::new(&bytes), 1, 2).unwrap();
            rejected(bytes, 3, 3);
        }
    }

    #[test]
    fn aac_without_extensions_cannot_signal_an_alternate_output_rate() {
        rejected(
            with_settings(
                vec![],
                16_000.0,
                element(0x78b5, 32_000f64.to_be_bytes()),
                AUDIO,
            ),
            3,
            3,
        );
    }

    #[test]
    fn aac_payload_must_at_least_fit_the_channel_element_and_end_marker() {
        for size in [2, 3] {
            rejected(
                with_settings(vec![], 32_000.0, vec![], &AUDIO[..size]),
                3,
                3,
            );
        }
    }

    #[test]
    fn video_with_display_transforms_cannot_silently_change_appearance() {
        for field in [0x54bb, 0x54b0, 0x54ba, 0x53b8, 0x7670] {
            rejected(with_picture_fields(element(field, [2])), 3, 1);
        }
        let colour = element(
            0x55b0,
            [
                (0x55b1, 1u8),
                (0x55b2, 8),
                (0x55b7, 2),
                (0x55b8, 2),
                (0x55b9, 1),
                (0x55ba, 1),
                (0x55bb, 1),
            ]
            .into_iter()
            .flat_map(|(id, code)| element(id, [code]))
            .collect::<Vec<_>>(),
        );
        rejected(with_picture_fields(colour), 3, 1);
    }

    #[test]
    fn idr_requires_zero_frame_number_after_the_picture_parameter_id() {
        rejected(changed(IDR, 5, 0xb9), 3, 1);
        rejected(changed(IDR, 6, 0xc0), 3, 1);
    }

    #[test]
    fn incompatible_avc_or_reordering_is_not_a_passthrough_candidate() {
        for bytes in [
            changed(b"V_MPEG4/ISO/AVC", 14, b'X'),
            changed(AVCC, 4, 0xfd),                      // two-byte NAL length
            changed(AVCC, 7, 0xff),                      // truncated SPS
            changed(AVCC, 12, 0xf0),                     // picture order count type 0
            changed(IDR, 3, 5),                          // NAL exceeds the block
            changed(IDR, 4, 0x41),                       // keyframe flag without IDR
            changed(P, 5, 0xa8),                         // B slice
            changed(&[0x81, 0x07, 0xbc, 0], 1, 0xff),    // negative timestamp
            changed(&[0x81, 0x07, 0xbc, 0], 1, 0),       // overlap
            changed(&500_000u64.to_be_bytes(), 0, 0xff), // timestamp overflow
        ] {
            rejected(bytes, 3, 1);
        }
    }

    #[test]
    fn oversized_audio_block_is_skipped_when_unselected_and_rejected_when_selected() {
        let mut bytes = movie();
        let end = bytes.len() + MAX_SAMPLE_BYTES as usize + 1 - AUDIO.len();
        // The last block and its two parents all terminate at EOF.
        for id in [
            &[0xa3][..],
            &[0x1f, 0x43, 0xb6, 0x75],
            &[0x18, 0x53, 0x80, 0x67],
        ] {
            let pos = bytes.windows(id.len()).rposition(|v| v == id).unwrap() + id.len();
            let len = (end - pos - 4) as u32;
            bytes[pos..pos + 4].copy_from_slice(&(0x1000_0000 | len).to_be_bytes());
        }
        bytes.resize(end, 0);
        index(&mut Cursor::new(&bytes), 1, 2).unwrap();
        rejected(bytes, 3, 3);
    }
}
