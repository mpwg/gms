// SPDX-License-Identifier: AGPL-3.0-or-later

//! Matroska cues and chapters (RFC 9559 §§5.1.5, 5.1.7 and 20).

use std::io::{self, Read, Seek};
use std::ops::Range;
use std::time::Duration;

use super::ebml::{Element, Reader, invalid};
use crate::{Chapter, Inspection, SeekPoint};

impl<R: Read + Seek> Reader<'_, R> {
    pub(super) fn chapters(&mut self, mut fields: Range<u64>) -> io::Result<Vec<Chapter>> {
        let mut selected = None;
        let mut found_default = false;
        while let Some(mut edition) = self.next(&mut fields)? {
            if edition.id != 0x45b9 {
                continue;
            }
            let mut default = false;
            let mut chapters = Vec::new();
            while let Some(field) = self.next(&mut edition.data)? {
                match field.id {
                    0x45db => default = self.flag(&field)?,
                    0xb6 => self.chapter(field.data, 1, &mut chapters)?,
                    _ => (),
                }
            }
            if chapters.is_empty() {
                return Err(invalid("missing ChapterAtom"));
            }
            // The first default edition wins, falling back to the first edition.
            if selected.is_none() || (default && !found_default) {
                selected = Some(chapters);
                found_default = default;
            }
        }
        selected.ok_or_else(|| invalid("missing EditionEntry"))
    }

    fn chapter(
        &mut self,
        mut fields: Range<u64>,
        depth: usize,
        chapters: &mut Vec<Chapter>,
    ) -> io::Result<()> {
        if depth > 16 || chapters.len() >= 4096 {
            return Err(invalid("too many or deeply nested Matroska chapters"));
        }
        let mut start = None;
        let mut title = None;
        let mut children = Vec::new();
        while let Some(mut field) = self.next(&mut fields)? {
            match field.id {
                0x91 => start = Some(Duration::from_nanos(self.uint(&field)?)),
                0x80 => {
                    let mut display = None;
                    while let Some(text) = self.next(&mut field.data)? {
                        if text.id == 0x85 {
                            display = Some(self.text(&text)?);
                        }
                    }
                    if display.is_none() {
                        return Err(invalid("missing ChapString"));
                    }
                    title = title.or(display);
                }
                0xb6 => children.push(field.data),
                _ => (),
            }
        }
        chapters.push(Chapter {
            start: start.ok_or_else(|| invalid("missing ChapterTimeStart"))?,
            title,
        });
        for child in children {
            self.chapter(child, depth + 1, chapters)?;
        }
        Ok(())
    }

    pub(super) fn cues(
        &mut self,
        mut fields: Range<u64>,
        base: u64,
        scale: u64,
        clusters: &[Element],
        result: &mut Inspection,
    ) -> io::Result<()> {
        let mut positions = Vec::new();
        while let Some(mut cue) = self.next(&mut fields)? {
            if cue.id != 0xbb {
                continue;
            }
            let mut ticks = None;
            while let Some(field) = self.next(&mut cue.data)? {
                match field.id {
                    0xb3 => ticks = Some(self.uint(&field)?),
                    0xb7 => positions.push(self.cue_position(field.data, base, clusters)?),
                    _ => (),
                }
            }
            let nanos = ticks
                .and_then(|t| t.checked_mul(scale))
                .ok_or_else(|| invalid("missing or overflowing CueTime"))?;
            if positions.is_empty() {
                return Err(invalid("missing CueTrackPositions"));
            }
            for (track, offset) in positions.drain(..) {
                if !result.tracks.iter().any(|t| t.number == track) {
                    return Err(invalid("unknown CueTrack"));
                }
                result.seek_points.push(SeekPoint {
                    track,
                    time: Duration::from_nanos(nanos),
                    offset,
                });
            }
        }
        if result.seek_points.is_empty() {
            return Err(invalid("missing CuePoint"));
        }
        Ok(())
    }

    fn cue_position(
        &mut self,
        mut fields: Range<u64>,
        base: u64,
        clusters: &[Element],
    ) -> io::Result<(u64, u64)> {
        let mut track = None;
        let mut cluster = None;
        let mut relative = None;
        while let Some(field) = self.next(&mut fields)? {
            match field.id {
                0xf7 => track = Some(self.uint(&field)?),
                0xf1 => cluster = Some(self.uint(&field)?),
                0xf0 => relative = Some(self.uint(&field)?),
                _ => (),
            }
        }
        let track = track.ok_or_else(|| invalid("missing CueTrack"))?;
        let offset = cluster
            .and_then(|c| base.checked_add(c))
            .ok_or_else(|| invalid("missing or overflowing CueClusterPosition"))?;
        let index = clusters
            .binary_search_by_key(&offset, |c| c.offset)
            .map_err(|_| invalid("CueClusterPosition does not reference a cluster"))?;
        let data = &clusters[index].data;
        let offset = match relative {
            Some(pos) if pos < data.end - data.start => data.start + pos,
            Some(_) => return Err(invalid("CueRelativePosition outside cluster")),
            None => offset,
        };
        Ok((track, offset))
    }
}
