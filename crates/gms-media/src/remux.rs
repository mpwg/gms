// SPDX-License-Identifier: AGPL-3.0-or-later

//! Selected Matroska elementary streams for fragmented MP4 delivery.

mod fmp4;

pub const MAX_SAMPLE_BYTES: u32 = 16 * 1024 * 1024;
pub const MAX_SEGMENT_BYTES: u64 = 64 * 1024 * 1024;

/// Compressed bytes in the original file. Both tracks share a presentation origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    pub offset: u64,
    pub size: u32,
    pub time_ns: u64,
    pub duration_ns: u64,
    pub keyframe: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tracks {
    pub width: u16,
    pub height: u16,
    pub avcc: Vec<u8>,
    pub sample_rate: u32,
    pub channels: u16,
    pub asc: Vec<u8>,
    pub video: Vec<Sample>,
    pub audio: Vec<Sample>,
}

use std::{
    io::{self, Read, Seek},
    ops::Range,
};

/// A half-open interval of the original media timeline.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Segment {
    pub start_ns: u64,
    pub duration_ns: u64,
    video: Range<usize>,
    audio: Range<usize>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn timeline_end(samples: &[Sample]) -> io::Result<u64> {
    let mut time = samples
        .first()
        .ok_or_else(|| invalid("empty track"))?
        .time_ns;
    for sample in samples {
        if sample.time_ns != time
            || sample.duration_ns == 0
            || !(1..=MAX_SAMPLE_BYTES).contains(&sample.size)
        {
            return Err(invalid("invalid sample or discontinuous timeline"));
        }
        time = time
            .checked_add(sample.duration_ns)
            .ok_or_else(|| invalid("timeline overflow"))?;
    }
    Ok(time)
}

fn split(video: &[Sample], audio: &[Sample], start_ns: u64) -> io::Result<Vec<Segment>> {
    const INTERVAL_NS: u64 = 4_000_000_000;
    let video_end = timeline_end(video)?;
    let audio_end = timeline_end(audio)?;
    if start_ns >= video_end
        || !video[0].keyframe
        || audio[0].time_ns >= video_end
        || audio_end <= video[0].time_ns
    {
        return Err(invalid("no playable interval"));
    }
    let mut frame = video
        .iter()
        .rposition(|s| s.keyframe && s.time_ns <= start_ns)
        .unwrap_or(0);
    let mut time = video[frame].time_ns;
    if frame == 0 {
        time = time.min(audio[0].time_ns);
    }
    // At a fresh seek include the entire AAC packet spanning the sync frame.
    // During sequential playback that packet is already in the preceding part.
    let mut sound = audio.partition_point(|s| s.time_ns + s.duration_ns <= time);
    let mut segments = Vec::new();
    for next in frame + 1..=video.len() {
        let end = if let Some(sample) = video.get(next) {
            if !sample.keyframe || sample.time_ns - time < INTERVAL_NS {
                continue;
            }
            sample.time_ns
        } else {
            video_end.max(audio_end)
        };
        let until = audio.partition_point(|s| s.time_ns < end);
        fmp4::fragment_size(&video[frame..next], &audio[sound..until])?;
        segments.push(Segment {
            start_ns: time,
            duration_ns: end - time,
            video: frame..next,
            audio: sound..until,
        });
        frame = next;
        sound = until;
        time = end;
    }
    Ok(segments)
}

/// A read-only session over the original file. Generate only requested fragments.
pub struct Remux<R> {
    source: R,
    tracks: Tracks,
    init: Vec<u8>,
    segments: Vec<Segment>,
}

impl<R: Read + Seek> Remux<R> {
    /// Select Matroska track numbers and seek to the nearest preceding sync frame.
    pub fn open(mut source: R, video: u64, audio: u64, start_ns: u64) -> io::Result<Self> {
        let tracks = crate::mkv::remux::index(&mut source, video, audio)?;
        let segments = split(&tracks.video, &tracks.audio, start_ns)?;
        let init = fmp4::init(&tracks)?;
        Ok(Self {
            source,
            tracks,
            init,
            segments,
        })
    }

    pub fn init(&self) -> &[u8] {
        &self.init
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// Return the complete fragment or an error. The index is zero based.
    pub fn fragment(&mut self, index: usize) -> io::Result<Vec<u8>> {
        let part = self
            .segments
            .get(index)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unknown fragment"))?;
        let sequence = u32::try_from(index + 1).map_err(|_| invalid("too many fragments"))?;
        fmp4::fragment(
            &mut self.source,
            &self.tracks,
            sequence,
            &self.tracks.video[part.video.clone()],
            &self.tracks.audio[part.audio.clone()],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(count: u64, step: u64, start: u64) -> Vec<Sample> {
        (0..count)
            .map(|i| Sample {
                offset: i,
                size: 1,
                time_ns: (start + i * step) * 1_000_000,
                duration_ns: step * 1_000_000,
                keyframe: true,
            })
            .collect()
    }

    #[test]
    fn splits_only_at_sync_frames_without_losing_or_repeating_aac() {
        let mut video = samples(10, 1000, 0);
        video[4].keyframe = false;
        let audio = samples(281, 32, 1000);
        let parts = split(&video, &audio, 0).unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(
            parts[0],
            Segment {
                start_ns: 0,
                duration_ns: 5_000_000_000,
                video: 0..5,
                audio: 0..125,
            }
        );
        assert_eq!(parts[1].video, 5..9);
        assert_eq!(parts[1].audio, 125..250);
        assert_eq!(parts[2].video, 9..10);
        assert_eq!(parts[2].audio, 250..281);
        assert_eq!(parts[2].duration_ns, 1_000_000_000);
    }

    #[test]
    fn seek_uses_the_preceding_sync_frame_and_the_matching_audio_position() {
        let mut video = samples(8, 1000, 0);
        video[5].keyframe = false;
        let audio = samples(218, 32, 1000);
        let parts = split(&video, &audio, 5_500_000_000).unwrap();
        assert_eq!(
            parts,
            [Segment {
                start_ns: 4_000_000_000,
                duration_ns: 4_000_000_000,
                video: 4..8,
                audio: 93..218,
            }]
        );
        assert!(split(&video, &audio, 8_000_000_000).is_err());
    }

    #[test]
    fn seeking_into_the_last_audio_packet_keeps_the_overlap_exactly_once() {
        let video = samples(10, 1000, 0);
        let audio = samples(94, 32, 1000);
        let parts = split(&video, &audio, 4_000_000_000).unwrap();
        assert_eq!(parts[0].audio, 93..94);
        assert_eq!(parts[1].audio, 94..94);
        let aligned = samples(126, 32, 0);
        assert_eq!(
            split(&video, &aligned, 4_000_000_000).unwrap()[0].audio,
            125..126
        );
    }

    #[test]
    fn a_truncated_or_oversize_group_cannot_produce_a_playlist() {
        let mut video = samples(5, 1000, 0);
        let audio = samples(125, 32, 0);
        for frame in &mut video {
            frame.size = MAX_SAMPLE_BYTES;
        }
        assert!(split(&video, &audio, 0).is_err());
        let mut video = samples(5, 1000, 0);
        video[1].time_ns += 500_000_000;
        assert!(split(&video, &audio, 0).is_err());
        video[1].time_ns -= 500_000_000;
        video[0].keyframe = false;
        assert!(split(&video, &audio, 0).is_err());
    }
}
