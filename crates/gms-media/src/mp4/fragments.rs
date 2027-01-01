// SPDX-License-Identifier: AGPL-3.0-or-later

//! ISO/IEC 14496-12:2015 §§8.8.8–8.8.11. A tfra entry is a hint.
//! Check the addressed fragment, track, run and sample before reporting it.

use super::{MAX_SEEK_POINTS, Pending, Source, Span, duration, invalid};
use crate::SeekPoint;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Seek};

pub(super) struct Fragment {
    body: Span,
    tracks: Vec<TrackRuns>,
}

struct TrackRuns {
    id: u64,
    counts: Vec<u32>,
}

impl Fragment {
    pub(super) fn new(body: Span) -> Self {
        Self {
            body,
            tracks: Vec::new(),
        }
    }

    fn check<R: Read + Seek>(
        &mut self,
        source: &mut Source<'_, R>,
        id: u64,
        [traf, trun, sample]: [usize; 3],
    ) -> io::Result<()> {
        // Consume each referenced fragment once, even for many index entries.
        while let Some((tag, body)) = source.next(&mut self.body)? {
            if &tag == b"traf" {
                self.tracks.push(source.track_runs(body)?);
            }
        }
        let count = self
            .tracks
            .get(traf)
            .filter(|track| track.id == id)
            .and_then(|track| track.counts.get(trun));
        if count.is_none_or(|&n| sample >= n as usize) {
            return Err(invalid("Invalid MP4 fragment sample reference"));
        }
        Ok(())
    }
}

fn unsigned(row: &mut &[u8], width: usize) -> io::Result<u64> {
    let bytes = row
        .split_off(..width)
        .ok_or_else(|| invalid("Short MP4 fragment entry"))?;
    Ok(bytes
        .iter()
        .fold(0, |value, &byte| (value << 8) | u64::from(byte)))
}

impl<R: Read + Seek> Source<'_, R> {
    fn track_runs(&mut self, mut traf: Span) -> io::Result<TrackRuns> {
        let mut id = None;
        let mut counts = Vec::new();
        while let Some((tag, mut body)) = self.next(&mut traf)? {
            match &tag {
                b"tfhd" if id.is_some() => return Err(invalid("Duplicate MP4 fragment header")),
                b"tfhd" => {
                    body.take(4)?;
                    id = Some(u64::from(self.word(&mut body)?));
                }
                b"trun" => {
                    let flags = self.word(&mut body)?;
                    let samples = self.word(&mut body)?;
                    // Each present field occupies one word, either once per run
                    // (data offset, first sample flags) or once per sample.
                    let header = u64::from((flags & 0x5).count_ones());
                    let stride = u64::from((flags & 0xf00).count_ones());
                    if body.len() != 4 * (header + stride * u64::from(samples)) {
                        return Err(invalid("Invalid MP4 track run size"));
                    }
                    counts.push(samples);
                }
                _ => {}
            }
        }
        let id = id.ok_or_else(|| invalid("Missing MP4 fragment header"))?;
        Ok(TrackRuns { id, counts })
    }

    pub(super) fn fragment_index(
        &mut self,
        mut index: Span,
        size: u64,
        tracks: &[Pending],
        fragments: &mut BTreeMap<u64, Fragment>,
        points: &mut Vec<SeekPoint>,
    ) -> io::Result<()> {
        let mut seen = BTreeSet::new();
        while let Some((tag, mut body)) = self.next(&mut index)? {
            if &tag == b"mfro" {
                if index.len() != 0
                    || body.len() != 8
                    || self.word(&mut body)? != 0
                    || u64::from(self.word(&mut body)?) != size
                {
                    return Err(invalid("Invalid MP4 fragment index footer"));
                }
                return Ok(());
            }
            if &tag != b"tfra" {
                continue;
            }
            let width = match self.word(&mut body)? {
                0 => 4,
                0x0100_0000 => 8,
                _ => return Err(invalid("Unsupported MP4 fragment index header")),
            };
            let track = u64::from(self.word(&mut body)?);
            let scale = tracks
                .iter()
                .find(|item| item.track.number == track)
                .and_then(|item| item.scale)
                .ok_or_else(|| invalid("Unknown MP4 fragment index track or timescale"))?;
            if !seen.insert(track) {
                return Err(invalid("Duplicate MP4 track fragment index"));
            }
            let fields = self.word(&mut body)?;
            if fields > 0x3f {
                return Err(invalid("Invalid MP4 fragment index widths"));
            }
            let widths = [4, 2, 0].map(|shift| (((fields >> shift) & 3) + 1) as usize);
            let stride = 2 * width + widths.iter().sum::<usize>();
            let count = self.word(&mut body)?;
            if u64::from(count) * stride as u64 != body.len()
                || count as usize > MAX_SEEK_POINTS - points.len()
            {
                return Err(invalid("Invalid MP4 fragment index size"));
            }
            let entries = self.bytes(body, MAX_SEEK_POINTS as u64 * 28)?;
            for mut row in entries.chunks_exact(stride) {
                let time = duration(unsigned(&mut row, width)?, scale);
                let offset = unsigned(&mut row, width)?;
                let mut target = [0; 3];
                for (number, width) in target.iter_mut().zip(widths) {
                    // tfra numbers start at one. Convert to zero-based indices.
                    *number = usize::try_from(unsigned(&mut row, width)?)
                        .ok()
                        .and_then(|n| n.checked_sub(1))
                        .ok_or_else(|| invalid("Invalid MP4 fragment entry number"))?;
                }
                let fragment = fragments
                    .get_mut(&offset)
                    .ok_or_else(|| invalid("MP4 index does not point to a movie fragment"))?;
                fragment.check(self, track, target)?;
                points.push(SeekPoint {
                    track,
                    time,
                    offset,
                });
            }
        }
        Err(invalid("Missing MP4 fragment index footer"))
    }
}
