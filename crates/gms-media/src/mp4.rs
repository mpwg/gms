// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only inspection of ISO base media files (ISO/IEC 14496-12:2026).
//! Only known box paths are traversed. Nesting cannot grow with input depth.

use crate::{Chapter, Inspection, Kind, Track};
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::num::NonZeroU32;
use std::time::Duration;

mod aac;
mod description;
mod fragments;
mod hdr10plus;
pub use hdr10plus::remux_hdr10plus;
mod samples;
pub mod subtitles;

#[cfg(test)]
mod tests;

const MAX_SEEK_POINTS: usize = 65_536;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Clone, Copy)]
struct Span {
    start: u64,
    end: u64,
}

impl Span {
    fn len(self) -> u64 {
        self.end - self.start
    }

    fn take(&mut self, length: u64) -> io::Result<Self> {
        if length > self.len() {
            return Err(invalid("MP4 field extends past its container"));
        }
        let start = self.start;
        self.start += length;
        Ok(Self {
            start,
            end: self.start,
        })
    }
}

struct Source<'a, R> {
    reader: &'a mut R,
    file_end: u64,
    budget: u64,
    boxes_left: usize,
    samples_left: u64,
    media: Vec<Span>,
}

impl<R: Read + Seek> Source<'_, R> {
    fn position(&mut self, bytes: Span) -> io::Result<()> {
        self.budget = self
            .budget
            .checked_sub(bytes.len())
            .ok_or_else(|| invalid("MP4 read budget exhausted"))?;
        self.reader.seek(SeekFrom::Start(bytes.start))?;
        Ok(())
    }

    fn read<const N: usize>(&mut self, span: &mut Span) -> io::Result<[u8; N]> {
        self.position(span.take(N as u64)?)?;
        let mut bytes = [0; N];
        self.reader.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    fn word(&mut self, span: &mut Span) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.read(span)?))
    }

    fn bytes(&mut self, span: Span, limit: u64) -> io::Result<Vec<u8>> {
        if span.len() > limit {
            return Err(invalid("MP4 metadata field too large"));
        }
        self.position(span)?;
        let mut bytes =
            vec![0; usize::try_from(span.len()).map_err(|_| invalid("MP4 size overflow"))?];
        self.reader.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    fn text(&mut self, span: Span) -> io::Result<Option<String>> {
        if span.len() > 4096 {
            return Ok(None);
        }
        let bytes = self.bytes(span, 4096)?;
        Ok(std::str::from_utf8(&bytes)
            .ok()
            .map(|s| s.trim_end_matches('\0'))
            .filter(|s| !s.is_empty())
            .map(str::to_owned))
    }

    fn next(&mut self, parent: &mut Span) -> io::Result<Option<([u8; 4], Span)>> {
        if parent.len() == 0 {
            return Ok(None);
        }
        self.boxes_left = self
            .boxes_left
            .checked_sub(1)
            .ok_or_else(|| invalid("Too many MP4 boxes"))?;
        let start = parent.start;
        let size = self.word(parent)?;
        let tag = self.read(parent)?;
        let size = match size {
            0 => self.file_end - start,
            1 => u64::from_be_bytes(self.read(parent)?),
            n => u64::from(n),
        };
        if &tag == b"uuid" {
            parent.take(16)?;
        }
        let payload = size
            .checked_sub(parent.start - start)
            .ok_or_else(|| invalid("MP4 box smaller than its header"))?;
        Ok(Some((tag, parent.take(payload)?)))
    }

    // Fail closed on boxes outside the supported profile. In particular,
    // edts and ctts could shift the entire presentation timeline.
    fn fields<const N: usize>(
        &mut self,
        mut parent: Span,
        tags: [&[u8; 4]; N],
        ignored: &[&[u8; 4]],
    ) -> io::Result<[Option<Span>; N]> {
        let mut fields = [None; N];
        while let Some((tag, body)) = self.next(&mut parent)? {
            if let Some(i) = tags.iter().position(|t| **t == tag) {
                if fields[i].replace(body).is_some() {
                    return Err(invalid("Duplicate MP4 field"));
                }
            } else if !ignored.contains(&&tag) {
                return Err(io::ErrorKind::Unsupported.into());
            }
        }
        Ok(fields)
    }

    fn timing(&mut self, body: &mut Span) -> io::Result<(NonZeroU32, Option<Duration>)> {
        let version = self.word(body)? >> 24;
        body.take(match version {
            0 => 8,
            1 => 16,
            _ => return Err(invalid("Unsupported MP4 timing version")),
        })?;
        let scale =
            NonZeroU32::new(self.word(body)?).ok_or_else(|| invalid("Zero MP4 timescale"))?;
        let ticks = if version == 1 {
            let ticks = u64::from_be_bytes(self.read(body)?);
            (ticks != u64::MAX).then_some(ticks)
        } else {
            let ticks = self.word(body)?;
            (ticks != u32::MAX).then_some(u64::from(ticks))
        };
        Ok((scale, ticks.map(|value| duration(value, scale))))
    }

    fn track(&mut self, mut trak: Span, chapter_id: &mut Option<u64>) -> io::Result<Pending> {
        let mut header = None;
        let mut media = None;
        let mut reference = None;
        while let Some((tag, mut body)) = self.next(&mut trak)? {
            match &tag {
                b"tkhd" => {
                    let flags = self.word(&mut body)?;
                    body.take(match flags >> 24 {
                        0 => 8,
                        1 => 16,
                        _ => return Err(invalid("Unsupported MP4 track header version")),
                    })?;
                    let id = self.word(&mut body)?;
                    if id == 0 || header.is_some() {
                        return Err(invalid("Invalid MP4 track header"));
                    }
                    header = Some((u64::from(id), flags & 1 != 0));
                }
                b"mdia" => media = Some(body),
                b"tref" => {
                    while let Some((kind, mut ids)) = self.next(&mut body)? {
                        if &kind == b"chap" && reference.is_none() {
                            reference = Some(u64::from(self.word(&mut ids)?));
                        }
                    }
                }
                _ => {}
            }
        }
        let (number, enabled) = header.ok_or_else(|| invalid("Missing MP4 track ID"))?;
        if enabled && chapter_id.is_none() {
            *chapter_id = reference;
        }
        let mut track = Track {
            number,
            enabled: Some(enabled),
            kind: Kind::Other,
            codec: None,
            profile: None,
            language: None,
            name: None,
            original: None,
            default: None,
            forced: None,
            duration: None,
            video: None,
            audio: None,
        };
        let mut scale = None;
        let mut table = None;
        let mut extended_language = None;
        let mut media = media.ok_or_else(|| invalid("Missing MP4 media box"))?;
        while let Some((tag, mut body)) = self.next(&mut media)? {
            match &tag {
                b"mdhd" => {
                    let (rate, time) = self.timing(&mut body)?;
                    scale = Some(rate);
                    track.duration = time;
                    let code = u16::from_be_bytes(self.read(&mut body)?);
                    let letters = [10, 5, 0].map(|shift| (((code >> shift) & 31) as u8) + 96);
                    if letters.iter().all(u8::is_ascii_lowercase) && &letters != b"und" {
                        track.language = String::from_utf8(letters.to_vec()).ok();
                    }
                }
                b"elng" => {
                    body.take(4)?;
                    extended_language = self.text(body)?.filter(|s| !s.eq_ignore_ascii_case("und"));
                }
                b"hdlr" => {
                    body.take(8)?;
                    track.kind = match &self.read(&mut body)? {
                        b"vide" => Kind::Video,
                        b"soun" => Kind::Audio,
                        b"sbtl" | b"subt" | b"clcp" => Kind::Subtitle,
                        _ => Kind::Other,
                    };
                    body.take(12)?;
                    track.name = self.text(body)?;
                }
                b"minf" => {
                    while let Some((kind, child)) = self.next(&mut body)? {
                        if &kind == b"stbl" {
                            table = Some(child);
                        }
                    }
                }
                _ => {}
            }
        }
        track.language = extended_language.or(track.language);
        Ok(Pending {
            track,
            scale,
            table,
        })
    }

    fn chapters(&mut self, mut list: Span) -> io::Result<Vec<Chapter>> {
        match self.word(&mut list)? >> 24 {
            0 => {}
            1 => {
                list.take(4)?;
            }
            _ => return Ok(Vec::new()),
        }
        let [count] = self.read(&mut list)?;
        let mut chapters = Vec::new();
        for _ in 0..count {
            let ticks = u64::from_be_bytes(self.read(&mut list)?);
            let [len] = self.read(&mut list)?;
            chapters.push(Chapter {
                start: Duration::new(ticks / 10_000_000, ((ticks % 10_000_000) * 100) as u32),
                title: self.text(list.take(u64::from(len))?)?,
            });
        }
        Ok(chapters)
    }
}

struct Pending {
    track: Track,
    scale: Option<NonZeroU32>,
    table: Option<Span>,
}

fn duration(ticks: u64, scale: NonZeroU32) -> Duration {
    let scale = u64::from(scale.get());
    Duration::new(
        ticks / scale,
        (ticks % scale * 1_000_000_000 / scale) as u32,
    )
}

/// Inspect a seekable MP4 source from byte zero, reading at most `budget` bytes.
/// Classic sample tables yield seek points on the track decode timeline.
/// With no explicit sync table, a subset of chunk starts represents the track.
/// Fragmented files contribute only explicit `tfra` entries. These carry
/// presentation times in the track timescale and point to the `moof` header.
/// Neither form is adjusted for edit lists or converted to another timeline.
/// Only chapter text is read from media samples. Inspection is limited to
/// 65,536 boxes, 256 tracks, 4,000,000 indexed samples, 1,024 chapters and
/// 65,536 seek points. Invalid metadata and exhausted limits return
/// [`io::ErrorKind::InvalidData`]. Underlying I/O errors propagate unchanged.
pub fn inspect<R: Read + Seek>(reader: &mut R, budget: u64) -> io::Result<Inspection> {
    let mut file = Span {
        start: 0,
        end: reader.seek(SeekFrom::End(0))?,
    };
    let mut source = Source {
        reader,
        file_end: file.end,
        budget,
        boxes_left: 65_536,
        samples_left: 4_000_000,
        media: Vec::new(),
    };
    let mut movie = None;
    let mut fragments = BTreeMap::new();
    let mut index = None;
    let mut start = file.start;
    while let Some((tag, body)) = source.next(&mut file)? {
        match &tag {
            b"moov" if movie.is_some() => return Err(invalid("Duplicate MP4 movie")),
            b"moov" => movie = Some(body),
            b"mdat" => source.media.push(body),
            b"moof" => {
                fragments.insert(start, fragments::Fragment::new(body));
            }
            b"mfra" if index.is_some() => return Err(invalid("Duplicate MP4 fragment index")),
            b"mfra" => index = Some((body, body.end - start)),
            _ => {}
        }
        start = file.start;
    }
    let mut movie = movie.ok_or_else(|| invalid("Missing MP4 movie"))?;
    let mut result = Inspection::default();
    let mut pending = Vec::new();
    let mut chapter_id = None;
    let mut chapter_list = None;
    while let Some((tag, mut body)) = source.next(&mut movie)? {
        match &tag {
            b"mvhd" => result.duration = source.timing(&mut body)?.1,
            b"trak" => {
                if pending.len() == 256 {
                    return Err(invalid("Too many MP4 tracks"));
                }
                let item = source.track(body, &mut chapter_id)?;
                if pending
                    .iter()
                    .any(|other: &Pending| other.track.number == item.track.number)
                {
                    return Err(invalid("Duplicate MP4 track ID"));
                }
                pending.push(item);
            }
            b"udta" => {
                while let Some((tag, data)) = source.next(&mut body)? {
                    if &tag == b"chpl" {
                        chapter_list = Some(data);
                    }
                }
            }
            _ => {}
        }
    }
    for item in &mut pending {
        if let Some(table) = item.table {
            source.samples(table, item, chapter_id, &mut result)?;
        }
    }
    if let Some((body, size)) = index {
        source.fragment_index(
            body,
            size,
            &pending,
            &mut fragments,
            &mut result.seek_points,
        )?;
    }
    result
        .tracks
        .extend(pending.into_iter().map(|item| item.track));
    if result.chapters.is_empty()
        && let Some(data) = chapter_list
    {
        result.chapters = source.chapters(data)?;
    }
    Ok(result)
}
