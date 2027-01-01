// SPDX-License-Identifier: AGPL-3.0-or-later

//! Single-picture Matroska input for the profile in contracts/media/dv-mkv.md.

use super::{CLUSTER, CUES, Element, INFO, Reader, SEGMENT, TRACKS, hevc, invalid};
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

/// Framed bytes for the caller's separate configuration, picture and RPU checks.
pub struct Source {
    /// The complete dvvC configuration record from the track mapping.
    pub config: [u8; 24],
    /// Matroska maximum content light level in cd/m².
    pub max_cll: u16,
    /// Matroska maximum frame-average light level in cd/m².
    pub max_fall: u16,
    /// VPS, SPS, PPS, prefix SEI, IDR and RPU with four-byte start codes.
    pub annex_b: Vec<u8>,
}

/// Read a complete single-track document with one 40 ms picture at time zero.
/// Only the ordered subset in dv-mkv.md is accepted. Payload validation is
/// still required before treating the returned bytes as Dolby Vision 8.1.
pub fn read(reader: &mut (impl Read + Seek)) -> io::Result<Source> {
    let length = reader.seek(SeekFrom::End(0))?;
    if length > 4 * 1024 * 1024 {
        return Err(invalid("oversized Matroska picture"));
    }
    reader.rewind()?;
    let mut doc = Document {
        input: Reader::with_limits(reader, length, 64),
        rest: 0..length,
    };
    doc.group(0x1a45dfa3, |header| {
        header.integers(&[(0x4286, 1), (0x42f7, 1), (0x42f2, 4), (0x42f3, 8)])?;
        header.literal(0x4282, b"matroska")?;
        header.integers(&[(0x4287, 4), (0x4285, 2)])
    })?;
    let source = doc.group(SEGMENT, Document::segment)?;
    if !doc.rest.is_empty() {
        return Err(invalid("trailing Matroska data"));
    }
    Ok(source)
}

// Keep the next sibling range separate at every level. The fixed grammar
// rejects extra fields, duplicate tracks and all content transformations.
struct Document<'a, R> {
    input: Reader<'a, R>,
    rest: Range<u64>,
}

impl<R: Read + Seek> Document<'_, R> {
    fn field(&mut self, id: u32) -> io::Result<Element> {
        self.input
            .next(&mut self.rest)?
            .filter(|field| field.id == id && field.len() != 0)
            .ok_or_else(|| invalid("missing or unexpected Matroska field"))
    }

    fn group<T>(
        &mut self,
        id: u32,
        parse: impl FnOnce(&mut Self) -> io::Result<T>,
    ) -> io::Result<T> {
        let contents = self.field(id)?.data;
        let siblings = std::mem::replace(&mut self.rest, contents);
        let result = parse(self)?;
        if !self.rest.is_empty() {
            return Err(invalid("unexpected Matroska children"));
        }
        self.rest = siblings;
        Ok(result)
    }

    fn integers(&mut self, fields: &[(u32, u64)]) -> io::Result<()> {
        for &(id, value) in fields {
            let field = self.field(id)?;
            if self.input.uint(&field)? != value {
                return Err(invalid("unexpected Matroska integer"));
            }
        }
        Ok(())
    }

    fn fixed<const N: usize>(&mut self, id: u32) -> io::Result<[u8; N]> {
        let field = self.field(id)?;
        if field.len() != N as u64 {
            return Err(invalid("unexpected Matroska field length"));
        }
        self.input.prefix(&field)
    }

    fn literal<const N: usize>(&mut self, id: u32, value: &[u8; N]) -> io::Result<()> {
        if self.fixed(id)? != *value {
            return Err(invalid("unexpected Matroska field value"));
        }
        Ok(())
    }

    fn segment(&mut self) -> io::Result<Source> {
        let base = self.rest.start;
        self.group(INFO, |info| {
            info.integers(&[(0x2ad7b1, 1_000_000)])?;
            info.literal(0x4489, &40f64.to_be_bytes())?;
            for id in [0x4d80, 0x5741] {
                let app = info.field(id)?;
                if info.input.text(&app)?.len() as u64 != app.len() {
                    return Err(invalid("padded Matroska application name"));
                }
            }
            Ok(())
        })?;
        let mut source = self.group(TRACKS, |tracks| tracks.group(0xae, Self::track))?;
        let position = self.rest.start - base;
        self.group(CLUSTER, |cluster| {
            cluster.integers(&[(0xe7, 0)])?;
            cluster.block(&mut source.annex_b)
        })?;
        self.group(CUES, |cues| {
            cues.group(0xbb, |cue| {
                cue.integers(&[(0xb3, 0)])?;
                cue.group(0xb7, |track| track.integers(&[(0xf7, 1), (0xf1, position)]))
            })
        })?;
        Ok(source)
    }

    fn track(&mut self) -> io::Result<Source> {
        self.integers(&[
            (0xd7, 1),
            (0x73c5, 1),
            (0x83, 1),
            (0x9c, 0),
            (0x23e383, 40_000_000),
        ])?;
        self.literal(0x22b59c, b"und")?;
        self.literal(0x86, b"V_MPEGH/ISO/HEVC")?;
        let private = self.field(0x63a2)?;
        if private.len() > 23 + 3 * (5 + u64::from(u16::MAX)) {
            return Err(invalid("oversized HEVC configuration record"));
        }
        let mut record = vec![0; private.len() as usize];
        self.input.read(&mut record)?;
        let annex_b = parameters(&record)?;
        let config = self.group(0x41e4, |mapping| {
            mapping.literal(0x41e7, b"dvvC")?;
            mapping.fixed(0x41ed)
        })?;
        let (max_cll, max_fall) = self.group(0xe0, |video| {
            video.integers(&[(0x9a, 2), (0xb0, 3840), (0xba, 2160)])?;
            video.group(0x55b0, Self::colour)
        })?;
        Ok(Source {
            config,
            annex_b,
            max_cll,
            max_fall,
        })
    }

    fn colour(&mut self) -> io::Result<(u16, u16)> {
        self.integers(&[
            (0x55b1, 9),
            (0x55b2, 10),
            (0x55b7, 2),
            (0x55b8, 2),
            (0x55b9, 1),
            (0x55ba, 16),
            (0x55bb, 9),
        ])?;
        let peak = self.field(0x55bc)?;
        let max_cll: u16 = self.input.number(&peak)?;
        let average = self.field(0x55bd)?;
        let max_fall: u16 = self.input.number(&average)?;
        if max_fall == 0 || max_fall > max_cll || max_cll > 1000 {
            return Err(invalid("inconsistent Matroska content light levels"));
        }
        self.group(0x55d0, |mastering| {
            // RFC 9559 orders the primaries as red, green, blue, then white.
            let values = [
                0.708_f64, 0.292, 0.17, 0.797, 0.131, 0.046, 0.3127, 0.329, 1000., 0.0001,
            ];
            for (id, value) in (0x55d1..).zip(values) {
                mastering.literal(id, &value.to_be_bytes())?;
            }
            Ok(())
        })?;
        Ok((max_cll, max_fall))
    }

    fn block(&mut self, out: &mut Vec<u8>) -> io::Result<()> {
        let block = self.field(0xa3)?;
        if self.input.prefix::<4>(&block)? != [0x81, 0, 0, 0x80] {
            return Err(invalid("expected one unlaced keyframe at zero"));
        }
        // The entire file fits 4 MiB. Four-byte lengths become start codes
        // in place, so the resulting access unit also fits that budget.
        let start = out.len();
        out.resize(start + block.len() as usize - 4, 0);
        let mut remaining = &mut out[start..];
        self.input.read(remaining)?;
        for kind in [39, 20, 62] {
            let (length, rest) = remaining
                .split_first_chunk_mut::<4>()
                .ok_or_else(|| invalid("missing HEVC unit length"))?;
            let size = u32::from_be_bytes(*length) as usize;
            let (unit, tail) = rest
                .split_at_mut_checked(size)
                .ok_or_else(|| invalid("HEVC unit exceeds block"))?;
            check_nal(unit, kind)?;
            *length = [0, 0, 0, 1];
            remaining = tail;
        }
        if !remaining.is_empty() {
            return Err(invalid("extra HEVC block data"));
        }
        Ok(())
    }
}

fn parameters(record: &[u8]) -> io::Result<Vec<u8>> {
    let mut arrays = record
        .get(23..)
        .ok_or_else(|| invalid("short HEVC record"))?;
    let mut units: [&[u8]; 3] = [&[]; 3];
    for (unit, kind) in units.iter_mut().zip([32, 33, 34]) {
        let (header, data) = arrays
            .split_first_chunk::<5>()
            .ok_or_else(|| invalid("missing HEVC parameter array"))?;
        let size = u16::from_be_bytes([header[3], header[4]]);
        (*unit, arrays) = data
            .split_at_checked(usize::from(size))
            .ok_or_else(|| invalid("short HEVC parameter set"))?;
        check_nal(unit, kind)?;
    }
    // Rebuild every header and array from the actual parameter sets. This
    // checks the profile, timing, length size, array types and unit counts.
    if hevc::configuration(units)? != record {
        return Err(invalid("inconsistent HEVC configuration record"));
    }
    let mut out = Vec::with_capacity(record.len());
    for nal in units {
        out.extend([0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    Ok(out)
}

fn check_nal(unit: &[u8], kind: u8) -> io::Result<()> {
    if unit.len() < 3
        || !unit.starts_with(&[kind << 1, 1])
        || (kind == 20 && unit[2] & 0x80 == 0)
        || unit.last() == Some(&0)
    {
        return Err(invalid("unexpected HEVC NAL framing"));
    }
    // H.265 §7.4.2.1. Preserve the EBSP unchanged, but never introduce a
    // second Annex B start code or pass a malformed escape to the decoder.
    for (i, triple) in unit.windows(3).enumerate() {
        match triple {
            [0, 0, 0..=2] => return Err(invalid("unescaped HEVC byte sequence")),
            [0, 0, 3] if unit.get(i + 3).is_some_and(|&b| b > 3) => {
                return Err(invalid("invalid HEVC emulation prevention"));
            }
            _ => (),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
