// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fragmented MP4 for AVC and AAC-LC. RFC 8216 §3.3 and W3C ISO BMFF
//! Byte Stream Format (2026) §§3–4 require empty initial sample tables,
//! per-track decode times and movie-fragment-relative addressing.

use super::{MAX_SAMPLE_BYTES, MAX_SEGMENT_BYTES, Sample, Tracks, invalid};
use std::io::{self, Read, Seek, SeekFrom};

const VIDEO_RATE: u32 = 90_000;
const IDENTITY: [u32; 9] = [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30];
const ISO6: u32 = u32::from_be_bytes(*b"iso6");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Track {
    Video = 1,
    Audio = 2,
}

fn check_config(tracks: &Tracks) -> io::Result<()> {
    // The input parser verifies the codec profiles and parameter sets.
    // Check the field widths and descriptor layout used by this writer.
    if tracks.width == 0
        || tracks.height == 0
        || !(7..=MAX_SAMPLE_BYTES as usize).contains(&tracks.avcc.len())
        || tracks.avcc[0] != 1
        || tracks.avcc[4] != 0xff
        || tracks.channels == 0
        || !(1..=0xffff).contains(&tracks.sample_rate)
        || tracks.asc.len() != 2
    {
        return Err(invalid("Unsupported MP4 sample description"));
    }
    Ok(())
}

// Write nested boxes into the final buffer. Both the initialization data
// and the complete segment are bounded below the 32-bit box size limit.
#[derive(Default)]
struct Boxes(Vec<u8>);

impl Boxes {
    fn words(&mut self, values: &[u32]) {
        for value in values {
            self.0.extend(value.to_be_bytes());
        }
    }

    fn begin(&mut self, tag: &[u8; 4]) -> usize {
        let start = self.0.len();
        self.0.extend([0; 4]);
        self.0.extend(tag);
        start
    }

    fn end(&mut self, start: usize) {
        let size = (self.0.len() - start) as u32;
        self.0[start..start + 4].copy_from_slice(&size.to_be_bytes());
    }

    fn fields(&mut self, tag: &[u8; 4], values: &[u32]) {
        let start = self.begin(tag);
        self.words(values);
        self.end(start);
    }

    fn avc(&mut self, tracks: &Tracks) {
        let entry = self.begin(b"avc1");
        self.words(&[0, 1, 0, 0, 0, 0]);
        self.0.extend(tracks.width.to_be_bytes());
        self.0.extend(tracks.height.to_be_bytes());
        self.words(&[72 << 16, 72 << 16, 0]);
        self.0.extend(1u16.to_be_bytes()); // one frame per sample
        self.0.extend([0; 32]); // compressor name
        self.0.extend([0, 24, 0xff, 0xff]);
        let config = self.begin(b"avcC");
        self.0.extend_from_slice(&tracks.avcc);
        self.end(config);
        self.end(entry);
    }

    fn aac(&mut self, tracks: &Tracks) {
        let entry = self.begin(b"mp4a");
        self.words(&[
            0,
            1,
            0,
            0,
            u32::from(tracks.channels) << 16 | 16,
            0,
            tracks.sample_rate << 16,
        ]);
        let config = self.begin(b"esds");
        self.words(&[0]);
        // ISO/IEC 14496-1 Systems descriptors with two-byte AudioSpecificConfig.
        self.0.extend([3, 25, 0, 2, 0]); // ES_ID 2
        self.0.extend([4, 17, 0x40, 0x15]); // MPEG-4 audio
        self.0.extend([0; 11]); // no declared buffer or bit rates
        self.0.extend([5, 2]);
        self.0.extend_from_slice(&tracks.asc);
        self.0.extend([6, 1, 2]); // SLConfigDescriptor for MP4
        self.end(config);
        self.end(entry);
    }

    fn track(&mut self, tracks: &Tracks, kind: Track) {
        let (handler, rate, volume, width, height) = match kind {
            Track::Video => (
                b"vide",
                VIDEO_RATE,
                0,
                u32::from(tracks.width),
                u32::from(tracks.height),
            ),
            Track::Audio => (b"soun", tracks.sample_rate, 1 << 24, 0, 0),
        };
        let track = self.begin(b"trak");
        let header = self.begin(b"tkhd");
        self.words(&[3, 0, 0, kind as u32, 0, 0, 0, 0, 0, volume]);
        self.words(&IDENTITY);
        self.words(&[width << 16, height << 16]);
        self.end(header);

        let media = self.begin(b"mdia");
        self.fields(b"mdhd", &[0, 0, 0, rate, 0, 0x55c4_0000]); // und
        let hdlr = self.begin(b"hdlr");
        self.words(&[0, 0]);
        self.0.extend(handler);
        self.0.extend([0; 13]);
        self.end(hdlr);
        let info = self.begin(b"minf");
        match kind {
            Track::Video => self.fields(b"vmhd", &[1, 0, 0]),
            Track::Audio => self.fields(b"smhd", &[0, 0]),
        }
        let data = self.begin(b"dinf");
        let references = self.begin(b"dref");
        self.words(&[0, 1]);
        self.fields(b"url ", &[1]); // self-contained
        self.end(references);
        self.end(data);

        let table = self.begin(b"stbl");
        let descriptions = self.begin(b"stsd");
        self.words(&[0, 1]);
        match kind {
            Track::Video => self.avc(tracks),
            Track::Audio => self.aac(tracks),
        }
        self.end(descriptions);
        self.fields(b"stts", &[0, 0]);
        self.fields(b"stsc", &[0, 0]);
        self.fields(b"stsz", &[0, 0, 0]);
        self.fields(b"stco", &[0, 0]);
        self.end(table);
        self.end(info);
        self.end(media);
        self.end(track);
    }
}

fn preflight(tracks: &Tracks) -> io::Result<()> {
    check_config(tracks)?;
    // Validate every planned run before a client can request a fragment.
    for entry in timed_samples(Track::Video, VIDEO_RATE, &tracks.video).chain(timed_samples(
        Track::Audio,
        tracks.sample_rate,
        &tracks.audio,
    )) {
        entry?;
    }
    Ok(())
}

pub(super) fn init(tracks: &Tracks) -> io::Result<Vec<u8>> {
    preflight(tracks)?;
    let mut out = Boxes::default();
    out.fields(b"ftyp", &[ISO6, 0, ISO6]);
    let movie = out.begin(b"moov");
    let header = out.begin(b"mvhd");
    out.words(&[0, 0, 0, VIDEO_RATE, 0, 1 << 16, 1 << 24, 0, 0]);
    out.words(&IDENTITY);
    out.words(&[0, 0, 0, 0, 0, 0, 3]);
    out.end(header);
    out.track(tracks, Track::Video);
    out.track(tracks, Track::Audio);
    let defaults = out.begin(b"mvex");
    for kind in [Track::Video, Track::Audio] {
        out.fields(b"trex", &[0, kind as u32, 1, 0, 0, 0]);
    }
    out.end(defaults);
    out.end(movie);
    Ok(out.0)
}

// Both rates are at most 90 kHz, so even u64::MAX nanoseconds fit in u64 ticks.
fn ticks(ns: u64, rate: u32) -> u64 {
    ((u128::from(ns) * u128::from(rate) + 500_000_000) / 1_000_000_000) as u64
}

fn timed_samples(
    kind: Track,
    rate: u32,
    samples: &[Sample],
) -> impl Iterator<Item = io::Result<(&Sample, u32)>> {
    let mut previous_end = None;
    samples.iter().map(move |sample| {
        let start = ticks(sample.time_ns, rate);
        if previous_end.is_some_and(|end| start != end) {
            return Err(invalid("Discontinuous MP4 track run"));
        }
        let end = sample
            .time_ns
            .checked_add(sample.duration_ns)
            .ok_or_else(|| invalid("MP4 sample time overflow"))?;
        // Absolute endpoints prevent cumulative drift from rounding durations.
        let end = ticks(end, rate);
        let duration = u32::try_from(end - start).map_err(|_| invalid("MP4 duration overflow"))?;
        if duration == 0 || (kind == Track::Audio && duration != 1024) {
            return Err(invalid("Unsupported MP4 sample duration"));
        }
        previous_end = Some(end);
        Ok((sample, duration))
    })
}

pub(super) fn fragment_size(video: &[Sample], audio: &[Sample]) -> io::Result<usize> {
    if !video.first().is_some_and(|s| s.keyframe) {
        return Err(invalid("MP4 fragment must start on a sync frame"));
    }
    // styp, moof with mfhd, mdat, and per-track traf/tfhd/tfdt/trun headers.
    let mut total = 20 + 24 + 8 + if audio.is_empty() { 64 } else { 128 };
    for sample in video.iter().chain(audio) {
        total += 12 + u64::from(sample.size); // trun row and compressed sample
        if !(1..=MAX_SAMPLE_BYTES).contains(&sample.size) || total > MAX_SEGMENT_BYTES {
            return Err(invalid("Invalid MP4 sample or fragment size"));
        }
    }
    Ok(total as usize)
}

impl Boxes {
    fn run(&mut self, kind: Track, rate: u32, samples: &[Sample]) -> io::Result<usize> {
        let track = self.begin(b"traf");
        self.fields(b"tfhd", &[0x020000, kind as u32]); // default-base-is-moof
        let time = ticks(samples[0].time_ns, rate);
        let decode_time = self.begin(b"tfdt");
        self.words(&[1 << 24]); // version 1
        self.0.extend(time.to_be_bytes());
        self.end(decode_time);
        let run = self.begin(b"trun");
        self.words(&[0x701, samples.len() as u32]); // offset, duration, size, flags
        let offset = self.0.len();
        self.words(&[0]);
        for entry in timed_samples(kind, rate, samples) {
            let (sample, duration) = entry?;
            let flags = if kind == Track::Audio || sample.keyframe {
                0x0200_0000 // independent sync sample
            } else {
                0x0101_0000 // dependent non-sync sample
            };
            self.words(&[duration, sample.size, flags]);
        }
        self.end(run);
        self.end(track);
        Ok(offset)
    }
}

pub(super) fn fragment<R: Read + Seek>(
    source: &mut R,
    tracks: &Tracks,
    sequence: u32,
    video: &[Sample],
    audio: &[Sample],
) -> io::Result<Vec<u8>> {
    check_config(tracks)?;
    let size = fragment_size(video, audio)?;
    let file_size = source.seek(SeekFrom::End(0))?;
    for sample in video.iter().chain(audio) {
        if sample
            .offset
            .checked_add(u64::from(sample.size))
            .is_none_or(|end| end > file_size)
        {
            return Err(invalid("MP4 sample outside source"));
        }
    }
    let mut out = Boxes(Vec::with_capacity(size));
    out.fields(b"styp", &[ISO6, 0, ISO6]);
    let movie = out.begin(b"moof");
    out.fields(b"mfhd", &[0, sequence]);
    let video_offset = out.run(Track::Video, VIDEO_RATE, video)?;
    let audio_offset = if audio.is_empty() {
        None
    } else {
        Some(out.run(Track::Audio, tracks.sample_rate, audio)?)
    };
    out.end(movie);
    let media = out.begin(b"mdat");
    for (offset, samples) in [(Some(video_offset), video), (audio_offset, audio)] {
        let Some(offset) = offset else { continue };
        // The entire fragment fits in a signed 32-bit trun data_offset.
        let relative = (out.0.len() - movie) as i32;
        out.0[offset..offset + 4].copy_from_slice(&relative.to_be_bytes());
        for sample in samples {
            source.seek(SeekFrom::Start(sample.offset))?;
            let start = out.0.len();
            out.0.resize(start + sample.size as usize, 0);
            source.read_exact(&mut out.0[start..])?;
        }
    }
    out.end(media);
    debug_assert_eq!(out.0.len(), size);
    Ok(out.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn tracks() -> Tracks {
        Tracks {
            width: 32,
            height: 32,
            avcc: vec![
                1, 66, 192, 13, 255, 225, 0, 7, 0x67, 66, 192, 13, 0xda, 0x25, 0x90, 1, 0, 4, 0x68,
                0xce, 0x3c, 0x80,
            ],
            sample_rate: 32_000,
            channels: 1,
            asc: vec![0x12, 0x88],
            video: vec![],
            audio: vec![],
        }
    }

    fn word(bytes: &[u8], offset: usize) -> u32 {
        u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    fn take<'a>(boxes: &mut &'a [u8], kind: &[u8; 4]) -> &'a [u8] {
        let (head, rest) = boxes.split_at(word(boxes, 0) as usize);
        assert_eq!(&head[4..8], kind);
        *boxes = rest;
        &head[8..]
    }

    #[test]
    fn initialization_declares_both_codecs_and_no_samples_before_fragments() {
        let data = init(&tracks()).unwrap();
        let mut bytes = data.as_slice();
        assert!(
            take(&mut bytes, b"ftyp")[8..]
                .as_chunks::<4>()
                .0
                .contains(b"iso6")
        );
        let mut movie = take(&mut bytes, b"moov");
        assert!(bytes.is_empty());
        assert_eq!(word(take(&mut movie, b"mvhd"), 16), 0);
        for (id, rate, media) in [(1, 90_000, b"vmhd"), (2, 32_000, b"smhd")] {
            let mut track = take(&mut movie, b"trak");
            let tkhd = take(&mut track, b"tkhd");
            assert_eq!((word(tkhd, 12), word(tkhd, 20)), (id, 0));
            let mut mdia = take(&mut track, b"mdia");
            assert_eq!(word(take(&mut mdia, b"mdhd"), 12), rate);
            take(&mut mdia, b"hdlr");
            let mut minf = take(&mut mdia, b"minf");
            take(&mut minf, media);
            take(&mut minf, b"dinf");
            let mut table = take(&mut minf, b"stbl");
            let mut entry = &take(&mut table, b"stsd")[8..];
            if id == 1 {
                let mut config = &take(&mut entry, b"avc1")[78..];
                assert_eq!(take(&mut config, b"avcC"), tracks().avcc);
            } else {
                let mut config = &take(&mut entry, b"mp4a")[28..];
                assert_eq!(&take(&mut config, b"esds")[26..28], tracks().asc);
            }
            for kind in [b"stts", b"stsc", b"stsz", b"stco"] {
                assert!(take(&mut table, kind).iter().all(|&b| b == 0));
            }
        }
        let mut defaults = take(&mut movie, b"mvex");
        for id in [1, 2] {
            let trex = take(&mut defaults, b"trex");
            assert_eq!((word(trex, 4), word(trex, 8)), (id, 1));
        }
        let probe = crate::mp4::inspect(&mut Cursor::new(data), 8192).unwrap();
        assert_eq!(probe.tracks.len(), 2);
        assert_eq!(probe.tracks[0].video.as_ref().unwrap().width, Some(32));
        assert_eq!(probe.tracks[1].profile.as_deref(), Some("AAC LC"));
        assert_eq!(probe.tracks[1].audio.as_ref().unwrap().channels, Some(1));
    }

    fn sample(offset: u64, size: u32, time_ns: u64, duration_ns: u64, keyframe: bool) -> Sample {
        Sample {
            offset,
            size,
            time_ns,
            duration_ns,
            keyframe,
        }
    }

    fn run<'a>(movie: &mut &'a [u8], id: u32, time: u64) -> &'a [u8] {
        let mut traf = take(movie, b"traf");
        let header = take(&mut traf, b"tfhd");
        assert_eq!((word(header, 0), word(header, 4)), (0x020000, id));
        let decode_time = take(&mut traf, b"tfdt");
        assert_eq!(word(decode_time, 0), 0x01000000);
        assert_eq!(decode_time[4..], time.to_be_bytes());
        let run = take(&mut traf, b"trun");
        assert_eq!(word(run, 0), 0x701);
        run
    }

    #[test]
    fn fragment_keeps_late_audio_and_points_to_unmodified_samples_by_track() {
        // Synthetic length-prefixed slice headers and a raw AAC-LC access unit.
        let idr = [0, 0, 0, 4, 0x65, 0xb8, 0x40, 0x80];
        let delta = [0, 0, 0, 4, 0x41, 0xe2, 0x28, 0xb0];
        let aac = [0, 200, 0, 7];
        let mut source = Cursor::new([&idr[..], &[0xff], &aac, &[0xff], &delta].concat());
        let video = [
            sample(0, 8, 0, 1_000_000_000, true),
            sample(14, 8, 1_000_000_000, 1_000_000_000, false),
        ];
        let audio = [sample(9, 4, 1_000_000_000, 32_000_000, false)];
        let data = fragment(&mut source, &tracks(), 7, &video, &audio).unwrap();
        let mut bytes = data.as_slice();
        take(&mut bytes, b"styp");
        let start = bytes;
        let mut moof = take(&mut bytes, b"moof");
        assert_eq!(word(take(&mut moof, b"mfhd"), 4), 7);
        let video = run(&mut moof, 1, 0);
        let audio = run(&mut moof, 2, 32_000);
        assert_eq!(word(video, 4), 2);
        assert_eq!(word(audio, 4), 1);
        assert_eq!(word(video, 12), 90_000);
        assert_eq!(word(video, 16), 8);
        assert_eq!(word(video, 20), 0x02000000);
        assert_eq!(word(video, 32), 0x01010000);
        assert_eq!(word(audio, 12), 1024);
        assert_eq!(word(audio, 20), 0x02000000);
        let payload = [&idr[..], &delta, &aac].concat();
        assert_eq!(&start[word(video, 8) as usize..], payload);
        assert_eq!(&start[word(audio, 8) as usize..], aac);
        assert_eq!(take(&mut bytes, b"mdat"), payload);
        assert!(bytes.is_empty());
    }

    #[test]
    fn late_video_only_run_uses_64_bit_time_and_rounds_endpoints_without_drift() {
        let start = 50_000_000_000_000;
        // 16,683,333 ns is just under 1501.5 ticks. Rounding each duration
        // separately loses a tick after only two samples.
        let video = [
            sample(0, 1, start, 16_683_333, true),
            sample(1, 1, start + 16_683_333, 16_683_333, false),
        ];
        let data = fragment(&mut Cursor::new([1, 2]), &tracks(), 2, &video, &[]).unwrap();
        let mut bytes = data.as_slice();
        take(&mut bytes, b"styp");
        let mut moof = take(&mut bytes, b"moof");
        take(&mut moof, b"mfhd");
        let video = run(&mut moof, 1, 4_500_000_000);
        assert_eq!((word(video, 12), word(video, 24)), (1501, 1502));
        assert!(moof.is_empty());
        assert_eq!(take(&mut bytes, b"mdat"), [1, 2]);
    }

    #[test]
    fn invalid_ranges_discontinuities_and_non_sync_starts_are_rejected() {
        let first = sample(0, 1, 0, 1_000_000_000, true);
        for invalid in [
            sample(0, 1, 0, 1_000_000_000, false),
            sample(0, 0, 0, 1_000_000_000, true),
            sample(0, 4, 0, 1_000_000_000, true),
            sample(u64::MAX, 1, 0, 1_000_000_000, true),
            sample(0, 1, 0, 1, true),
            sample(0, 1, u64::MAX, 1, true),
            sample(0, 1, 0, u64::MAX, true),
        ] {
            let err =
                fragment(&mut Cursor::new([1, 2]), &tracks(), 1, &[invalid], &[]).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }
        let gap = sample(1, 1, 1_001_000_000, 1_000_000_000, false);
        let short_audio = sample(1, 1, 0, 31_000_000, true);
        let mut source = Cursor::new([1, 2]);
        assert!(fragment(&mut source, &tracks(), 1, &[], &[]).is_err());
        assert!(
            fragment(
                &mut source,
                &tracks(),
                1,
                std::slice::from_ref(&first),
                &[short_audio]
            )
            .is_err()
        );
        assert!(fragment(&mut source, &tracks(), 1, &[first, gap], &[]).is_err());
    }

    #[test]
    fn planning_enforces_sync_start_and_counts_headers_in_the_segment_limit() {
        assert!(fragment_size(&[], &[]).is_err());
        assert!(fragment_size(&[sample(0, 1, 0, 1_000_000_000, false)], &[]).is_err());
        let mut video = vec![sample(0, 16_777_216, 0, 1_000_000_000, true); 4];
        let audio = [sample(0, 4, 0, 32_000_000, false)];
        // 180 header bytes, five 12-byte rows and four audio bytes.
        video[3].size -= 244;
        assert_eq!(fragment_size(&video, &audio).unwrap(), 67_108_864);
        video[3].size += 1;
        assert!(fragment_size(&video, &audio).is_err());
        video[0].size += 1;
        assert!(fragment_size(&video[..1], &[]).is_err());
    }

    #[test]
    fn initialization_checks_the_entire_timeline_before_advertising_fragments() {
        let mut input = tracks();
        input.video = vec![
            sample(0, 8, 0, 1_000_000_000, true),
            sample(8, 8, 1_000_000_000, 1_000_000_000, false),
        ];
        input.audio = vec![sample(16, 4, 1_000_000_000, 32_000_000, true)];
        assert!(init(&input).is_ok());
        // A nonzero nanosecond interval can round to zero in the video clock.
        for duration in [1, 50_000_000_000_000, u64::MAX] {
            input.video[1].duration_ns = duration;
            assert_eq!(init(&input).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        input.video[1].duration_ns = 1_000_000_000;
        input.audio[0].duration_ns = 31_000_000;
        assert_eq!(init(&input).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn initialization_refuses_truncating_the_rate_or_decoder_config() {
        for invalid in [
            Tracks {
                sample_rate: 96_000,
                ..tracks()
            },
            Tracks {
                asc: vec![0x12, 0x88, 0],
                ..tracks()
            },
            Tracks {
                avcc: vec![],
                ..tracks()
            },
        ] {
            assert_eq!(
                init(&invalid).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
}
