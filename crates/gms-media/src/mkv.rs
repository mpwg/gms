// SPDX-License-Identifier: AGPL-3.0-or-later

//! Matroska v4 metadata (RFC 9559).

pub mod adapt;
pub mod attachments;
mod ebml;
pub(crate) mod hevc;
mod index;
pub(crate) mod remux;
pub use remux::av1_opus;
pub mod subtitles;
pub mod vision;

use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::time::Duration;

use crate::{Audio, Inspection, Kind, Track, Video};
use ebml::{Element, Reader, invalid};

const SEGMENT: u32 = 0x18538067;
const INFO: u32 = 0x1549a966;
const TRACKS: u32 = 0x1654ae6b;
const CLUSTER: u32 = 0x1f43b675;
const CUES: u32 = 0x1c53bb6b;
const CHAPTERS: u32 = 0x1043a770;
const SEEK_HEAD: u32 = 0x114d9b74;
const ATTACHMENTS: u32 = 0x1941a469;
const TAGS: u32 = 0x1254c367;

fn set_once<T>(field: &mut Option<T>, value: T) -> io::Result<()> {
    if field.replace(value).is_some() {
        return Err(invalid("duplicate Matroska field"));
    }
    Ok(())
}

fn segment<R: Read + Seek>(
    input: &mut Reader<'_, R>,
    file: &mut Range<u64>,
) -> io::Result<Element> {
    let mut header = input
        .next(file)?
        .filter(|e| e.id == 0x1a45dfa3)
        .ok_or_else(|| invalid("missing EBML header"))?;
    let mut doc_type = None;
    let mut size_width = None;
    while let Some(field) = input.next(&mut header.data)? {
        match field.id {
            0x4282 => set_once(&mut doc_type, input.ascii(&field)?)?,
            0x42f7 if input.uint(&field)? != 1 => {
                return Err(invalid("unsupported EBMLReadVersion"));
            }
            0x4285 if !(1..=4).contains(&input.uint(&field)?) => {
                return Err(invalid("unsupported DocTypeReadVersion"));
            }
            0x42f2 if input.uint(&field)? != 4 => return Err(invalid("invalid EBMLMaxIDLength")),
            0x42f3 => {
                let max = input.uint(&field)?;
                if !(1..=8).contains(&max) {
                    return Err(invalid("invalid EBMLMaxSizeLength"));
                }
                set_once(&mut size_width, max as u32)?;
            }
            _ => (),
        }
    }
    if doc_type.as_deref() != Some("matroska") {
        return Err(invalid("expected Matroska DocType"));
    }
    input.max_size_width = size_width.unwrap_or(8);
    input
        .next_allow_unknown(file, Some(SEGMENT))?
        .filter(|e| e.id == SEGMENT)
        .ok_or_else(|| invalid("missing Matroska Segment"))
}

/// Read Matroska metadata from the beginning of a seekable document.
///
/// Limit inspection to `budget` bytes, at most 16 MiB and 262,144 elements.
/// Missing Language, FlagEnabled, FlagDefault and FlagForced use their Matroska
/// defaults (eng, true, true and false). LanguageBCP47 takes precedence.
/// Only an Audio element supplies audio metadata. Report the output
/// sampling frequency when available, omitting fractional rates.
/// Chapters use the default edition, flattened in file order. Cue offsets
/// address the cluster header or, for CueRelativePosition, the block.
pub fn inspect<R: Read + Seek>(reader: &mut R, budget: u64) -> io::Result<Inspection> {
    let mut file = 0..reader.seek(SeekFrom::End(0))?;
    reader.rewind()?;
    let mut input = Reader::new(reader, budget);
    let mut segment = segment(&mut input, &mut file)?;
    let segment_base = segment.data.start;
    let mut result = Inspection::default();
    let mut scale = 1_000_000;
    let mut ticks = None;
    let mut clusters: Vec<Element> = Vec::new();
    let mut cues = None;
    while let Some(mut item) = input.next_allow_unknown(&mut segment.data, Some(CLUSTER))? {
        // An unknown-sized cluster ends at the next level-one element. Walk
        // its child headers without searching for IDs in compressed payloads.
        if let Some(cluster) = clusters.last_mut().filter(|c| c.unknown_size) {
            if !matches!(
                item.id,
                INFO | TRACKS | CLUSTER | CUES | CHAPTERS | SEEK_HEAD | ATTACHMENTS | TAGS
            ) {
                continue;
            }
            cluster.data.end = item.offset;
            cluster.unknown_size = false;
        }
        match item.id {
            INFO => {
                while let Some(field) = input.next(&mut item.data)? {
                    match field.id {
                        0x2ad7b1 => {
                            scale = input.uint(&field)?;
                            if scale == 0 {
                                return Err(invalid("zero Matroska TimestampScale"));
                            }
                        }
                        0x4489 => ticks = Some(input.float(&field)?),
                        _ => (),
                    }
                }
            }
            TRACKS => {
                while let Some(field) = input.next(&mut item.data)? {
                    if field.id == 0xae {
                        let track = input.track(field.data)?;
                        if result.tracks.len() >= 256
                            || result.tracks.iter().any(|t| t.number == track.number)
                        {
                            return Err(invalid("too many or duplicate Matroska tracks"));
                        }
                        result.tracks.push(track);
                    }
                }
            }
            CLUSTER => {
                if item.unknown_size {
                    segment.data.start = item.data.start;
                }
                clusters.push(item);
            }
            CHAPTERS => result.chapters = input.chapters(item.data)?,
            CUES => {
                if cues.replace(item.data).is_some() {
                    return Err(invalid("duplicate Matroska Cues"));
                }
            }
            _ => (),
        }
    }
    if result.tracks.is_empty() {
        return Err(invalid("missing Matroska tracks"));
    }
    if let Some(ticks) = ticks {
        let duration = Duration::try_from_secs_f64(ticks * scale as f64 / 1e9)
            .map_err(|_| invalid("invalid Matroska Duration"))?;
        if duration.is_zero() {
            return Err(invalid("zero Matroska Duration"));
        }
        result.duration = Some(duration);
    }
    // Cues may precede their targets and the segment's time scale.
    if let Some(fields) = cues {
        input.cues(fields, segment_base, scale, &clusters, &mut result)?;
    }
    Ok(result)
}

impl<R: Read + Seek> Reader<'_, R> {
    fn track(&mut self, mut fields: Range<u64>) -> io::Result<Track> {
        let mut number = None;
        let mut kind = None;
        let mut codec = None;
        let mut name = None;
        let mut language = None;
        let mut bcp47 = None;
        let mut enabled = None;
        let mut default = None;
        let mut forced = None;
        let mut original = None;
        let mut video = None;
        let mut audio = None;
        let mut dolby_vision_profile = None;
        while let Some(field) = self.next(&mut fields)? {
            match field.id {
                0xd7 => set_once(&mut number, self.uint(&field)?)?,
                0x83 => set_once(
                    &mut kind,
                    match self.uint(&field)? {
                        0 => return Err(invalid("invalid Matroska TrackType")),
                        1 => Kind::Video,
                        2 => Kind::Audio,
                        17 => Kind::Subtitle,
                        _ => Kind::Other,
                    },
                )?,
                0x86 => set_once(&mut codec, self.ascii(&field)?)?,
                0x536e => set_once(&mut name, self.text(&field)?)?,
                0x22b59c => set_once(&mut language, self.ascii(&field)?)?,
                0x22b59d => set_once(&mut bcp47, self.ascii(&field)?)?,
                0xb9 => set_once(&mut enabled, self.flag(&field)?)?,
                0x88 => set_once(&mut default, self.flag(&field)?)?,
                0x55aa => set_once(&mut forced, self.flag(&field)?)?,
                0x55ae => set_once(&mut original, self.flag(&field)?)?,
                0xe0 => set_once(&mut video, self.picture(field.data)?)?,
                0xe1 => set_once(&mut audio, self.audio(field.data)?)?,
                0x41e4 => {
                    if let Some(profile) = self.block_mapping(field.data)? {
                        dolby_vision_profile = Some(profile);
                    }
                }
                _ => (),
            }
        }
        if codec.as_ref().is_none_or(String::is_empty) {
            return Err(invalid("missing or invalid Matroska CodecID"));
        }
        if let Some(picture) = &mut video {
            picture.dolby_vision_profile = dolby_vision_profile;
        }
        let kind = kind.ok_or_else(|| invalid("missing Matroska TrackType"))?;
        Ok(Track {
            number: number
                .filter(|&n| n != 0)
                .ok_or_else(|| invalid("missing or invalid TrackNumber"))?,
            kind,
            codec,
            profile: None,
            language: Some(bcp47.or(language).unwrap_or_else(|| "eng".into())),
            name,
            enabled: enabled.or(Some(true)),
            default: default.or(Some(true)),
            forced: forced.or(Some(false)),
            original,
            duration: None,
            video,
            audio: audio.filter(|_| kind == Kind::Audio),
        })
    }

    fn audio(&mut self, mut fields: Range<u64>) -> io::Result<Audio> {
        // RFC 9559 §5.1.4.1.29 and RFC 8794 §§11.1.6.8, 11.1.19.
        // Missing and empty mandatory fields inherit the same defaults.
        const DEFAULT_CHANNELS: u32 = 1;
        const DEFAULT_SAMPLING: f64 = 8_000.0;
        let mut channels = None;
        let mut sampling = None;
        let mut output = None;
        while let Some(field) = self.next(&mut fields)? {
            match field.id {
                0x9f if field.len() == 0 => set_once(&mut channels, DEFAULT_CHANNELS)?,
                0x9f => {
                    let count = self.number::<u32>(&field)?;
                    if count == 0 {
                        return Err(invalid("zero Matroska channel count"));
                    }
                    set_once(&mut channels, count)?;
                }
                0xb5 if field.len() == 0 => set_once(&mut sampling, DEFAULT_SAMPLING)?,
                0xb5 => set_once(&mut sampling, self.frequency(&field)?)?,
                0x78b5 => set_once(&mut output, self.frequency(&field)?)?,
                _ => (),
            }
        }
        let rate = output.or(sampling).unwrap_or(DEFAULT_SAMPLING);
        Ok(Audio {
            channels: Some(channels.unwrap_or(DEFAULT_CHANNELS)),
            sample_rate: (rate.fract() == 0.0).then_some(rate as u32),
        })
    }

    fn frequency(&mut self, field: &Element) -> io::Result<f64> {
        let rate = self.float(field)?;
        if rate <= 0.0 || rate > f64::from(u32::MAX) {
            return Err(invalid("Matroska sampling frequency out of range"));
        }
        Ok(rate)
    }

    fn picture(&mut self, mut fields: Range<u64>) -> io::Result<Video> {
        let mut video = Video::default();
        while let Some(field) = self.next(&mut fields)? {
            match field.id {
                0xb0 => video.width = Some(self.number(&field)?),
                0xba => video.height = Some(self.number(&field)?),
                0x55b0 => self.colour(field.data, &mut video)?,
                _ => (),
            }
        }
        if video.width.unwrap_or(0) == 0 || video.height.unwrap_or(0) == 0 {
            return Err(invalid("missing or zero Matroska video dimensions"));
        }
        Ok(video)
    }

    fn colour(&mut self, mut fields: Range<u64>, video: &mut Video) -> io::Result<()> {
        while let Some(mut field) = self.next(&mut fields)? {
            match field.id {
                0x55b1 => video.matrix = Some(self.number(&field)?),
                0x55b2 => video.bit_depth = Some(self.number(&field)?).filter(|&n| n != 0),
                0x55b9 => {
                    video.full_range = match self.uint(&field)? {
                        1 => Some(false),
                        2 => Some(true),
                        _ => None,
                    }
                }
                0x55ba => video.transfer = Some(self.number(&field)?),
                0x55bb => video.primaries = Some(self.number(&field)?),
                0x55bc => video.max_cll = Some(self.number(&field)?),
                0x55bd => video.max_fall = Some(self.number(&field)?),
                0x55d0 => {
                    while let Some(value) = self.next(&mut field.data)? {
                        if (0x55d1..=0x55da).contains(&value.id) {
                            let number = self.float(&value)?;
                            if number < 0.0 || (value.id <= 0x55d8 && number > 1.0) {
                                return Err(invalid("invalid Matroska mastering metadata"));
                            }
                            video.mastering_display = true;
                        }
                    }
                }
                _ => (),
            }
        }
        Ok(())
    }

    // DOVIDecoderConfigurationRecord starts with two version bytes, then
    // the seven-bit dv_profile (DASH-IF IOP v4.2, Annex C.2).
    fn block_mapping(&mut self, mut fields: Range<u64>) -> io::Result<Option<u8>> {
        let mut mapping = 0;
        let mut profile = None;
        while let Some(field) = self.next(&mut fields)? {
            match field.id {
                0x41e7 => mapping = self.uint(&field)?,
                0x41ed if field.len() >= 24 => profile = Some(self.prefix::<3>(&field)?[2] >> 1),
                _ => (),
            }
        }
        // Matroska dvcC, dvvC and dvwC Block Additional Mappings.
        if matches!(mapping, 0x64766343 | 0x64767643 | 0x64767743) {
            if profile.is_none() {
                return Err(invalid("missing Dolby Vision configuration record"));
            }
            Ok(profile)
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests;
