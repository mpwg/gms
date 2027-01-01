// SPDX-License-Identifier: AGPL-3.0-or-later

//! Classic sample tables. A chunk offset locates only its first sample.
//! Resolve sync samples and chapter titles with one pass over the runs.

use super::{Chapter, Inspection, Kind, Pending, Source, Span, duration, invalid};
use crate::SeekPoint;
use std::io::{self, Read, Seek};

fn word(bytes: &mut &[u8]) -> io::Result<u32> {
    let (value, rest) = bytes
        .split_first_chunk()
        .ok_or_else(|| invalid("Short MP4 sample table"))?;
    *bytes = rest;
    Ok(u32::from_be_bytes(*value))
}

// stts stores runs of (sample count, delta). Advance one sample at a time
// without expanding a potentially large run into an array of timestamps.
#[derive(Default)]
struct DecodeTimes<'a> {
    rows: &'a [u8],
    remaining: u32,
    delta: u32,
    ticks: u64,
}

impl DecodeTimes<'_> {
    fn advance(&mut self) -> io::Result<u64> {
        if self.remaining == 0 {
            self.remaining = word(&mut self.rows)?;
            self.delta = word(&mut self.rows)?;
            if self.remaining == 0 {
                return Err(invalid("Empty MP4 time run"));
            }
        }
        let time = self.ticks;
        // Both sample count and delta are at most u32::MAX.
        self.ticks += u64::from(self.delta);
        self.remaining -= 1;
        Ok(time)
    }

    fn exhausted(&self) -> bool {
        self.remaining == 0 && self.rows.is_empty()
    }
}

impl<R: Read + Seek> Source<'_, R> {
    fn table(&mut self, mut data: Span, stride: u64) -> io::Result<Vec<u8>> {
        data.take(4)?;
        let rows = self.word(&mut data)?;
        if data.len() != u64::from(rows) * stride {
            return Err(invalid("Invalid MP4 sample table size"));
        }
        self.bytes(data, 8_000_000)
    }

    fn chapter_title(&mut self, mut sample: Span) -> io::Result<Option<String>> {
        let size = u16::from_be_bytes(self.read(&mut sample)?);
        self.text(sample.take(u64::from(size))?)
    }

    fn chunk_payload(&self, offsets: &mut &[u8], wide: bool) -> io::Result<Span> {
        let mut offset = u64::from(word(offsets)?);
        if wide {
            offset = (offset << 32) | u64::from(word(offsets)?);
        }
        let slot = self.media.partition_point(|part| part.end <= offset);
        let Some(data) = self.media.get(slot).filter(|data| data.start <= offset) else {
            return Err(invalid("MP4 chunk outside media data"));
        };
        Ok(Span {
            start: offset,
            end: data.end,
        })
    }

    pub(super) fn samples(
        &mut self,
        mut table: Span,
        item: &mut Pending,
        chapter_id: Option<u64>,
        result: &mut Inspection,
    ) -> io::Result<()> {
        let track = &mut item.track;
        let mut descriptions = 0;
        let (mut times, mut sizes, mut offsets, mut mapping, mut sync) =
            (None, None, None, None, None);
        while let Some((tag, body)) = self.next(&mut table)? {
            match &tag {
                b"stsd" => descriptions = self.describe(body, track)?,
                b"stts" => times = Some(body),
                b"stsz" => sizes = Some(body),
                b"stco" | b"co64" => offsets = Some((body, &tag == b"co64")),
                b"stsc" => mapping = Some(body),
                b"stss" => sync = Some(body),
                _ => {}
            }
        }
        let chapters = Some(track.number) == chapter_id
            && matches!(track.codec.as_deref(), Some("text" | "tx3g"));
        if !chapters && track.codec.as_deref() == Some("tx3g") {
            track.kind = Kind::Subtitle;
        }
        if !chapters && !matches!(track.kind, Kind::Video | Kind::Audio) {
            return Ok(());
        }
        let (Some(scale), Some(times), Some(mut sizes), Some((offsets, wide)), Some(mapping)) =
            (item.scale, times, sizes, offsets, mapping)
        else {
            return Ok(());
        };
        sizes.take(4)?;
        let fixed_size = self.word(&mut sizes)?;
        let count = self.word(&mut sizes)?;
        if count == 0 {
            return Ok(());
        }
        self.samples_left = self
            .samples_left
            .checked_sub(u64::from(count))
            .ok_or_else(|| invalid("Too many MP4 samples"))?;
        if chapters && count > 1024 {
            return Err(invalid("Too many MP4 chapters"));
        }
        let size_bytes = if fixed_size == 0 {
            u64::from(count) * 4
        } else {
            0
        };
        if sizes.len() != size_bytes {
            return Err(invalid("Invalid MP4 sample sizes"));
        }
        let mut sizes = &self.bytes(sizes, 16_000_000)?[..];
        let mut times = DecodeTimes {
            rows: &self.table(times, 8)?,
            ..Default::default()
        };
        let mut mapping = &self.table(mapping, 12)?[..];
        let stride = if wide { 8 } else { 4 };
        let mut offsets = &self.table(offsets, stride)?[..];
        let chunks = offsets.len() as u64 / stride;
        // Without stss every sample is sync. Keep representative chunk starts.
        let spacing = chunks.div_ceil(4096);
        let sync_data = sync.map(|data| self.table(data, 4)).transpose()?;
        let (sync_rows, _) = sync_data.as_deref().unwrap_or_default().as_chunks::<4>();
        let mut sync_indices = sync_rows.iter().copied().map(u32::from_be_bytes).peekable();
        let mut next_chunk = word(&mut mapping)?;
        if next_chunk != 1 {
            return Err(invalid("MP4 chunk map must start at one"));
        }

        let mut samples_in_chunk = 0;
        let mut index = 0_u32;
        for chunk in 1..=chunks {
            if chunk == u64::from(next_chunk) {
                samples_in_chunk = word(&mut mapping)?;
                let description = word(&mut mapping)?;
                if samples_in_chunk == 0 || !(1..=descriptions).contains(&description) {
                    return Err(invalid("Invalid MP4 chunk mapping"));
                }
                next_chunk = if mapping.is_empty() {
                    u32::MAX
                } else {
                    let next = word(&mut mapping)?;
                    if next <= next_chunk || u64::from(next) > chunks {
                        return Err(invalid("Unordered MP4 chunk mapping"));
                    }
                    next
                };
            }
            if samples_in_chunk > count - index {
                return Err(invalid("Too many samples in MP4 chunk"));
            }
            let mut payload = self.chunk_payload(&mut offsets, wide)?;
            let implicit =
                sync.is_none() && (chunk == chunks || (chunk - 1).is_multiple_of(spacing));
            for position in 0..samples_in_chunk {
                index += 1;
                let ticks = times.advance()?;
                let size = if fixed_size == 0 {
                    word(&mut sizes)?
                } else {
                    fixed_size
                };
                let sample = payload.take(u64::from(size))?;
                let explicit = sync_indices.next_if_eq(&index).is_some();
                if chapters {
                    result.chapters.push(Chapter {
                        start: duration(ticks, scale),
                        title: self.chapter_title(sample)?,
                    });
                } else if explicit || (implicit && position == 0) {
                    if result.seek_points.len() == 65_536 {
                        return Err(invalid("Too many MP4 seek points"));
                    }
                    result.seek_points.push(SeekPoint {
                        track: track.number,
                        time: duration(ticks, scale),
                        offset: sample.start,
                    });
                }
            }
        }
        if index != count || !times.exhausted() || sync_indices.next().is_some() {
            return Err(invalid("Inconsistent MP4 sample counts"));
        }
        Ok(())
    }
}
