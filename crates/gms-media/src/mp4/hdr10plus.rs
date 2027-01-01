// SPDX-License-Identifier: AGPL-3.0-or-later

//! One unedited hvc1 track with a single contiguous chunk of independent IDRs.
//! See contracts/media/hdr-scenes.md for the accepted timing and metadata.

use super::{Source, Span, invalid};
use crate::video::{Sample, dynamic};
use std::io::{self, Read, Seek, SeekFrom};
use std::time::Duration;

const IDENTITY: [u32; 9] = [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30];

fn layout() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "expected single-track 25 fps UHD HEVC",
    )
}

/// Repackage a short HDR10+ MP4 as Matroska, preserving SEI and IDR bytes.
/// There is no separate audio or text track in this profile.
pub fn remux_hdr10plus(reader: &mut (impl Read + Seek)) -> io::Result<Vec<u8>> {
    let file_end = reader.seek(SeekFrom::End(0))?;
    let mut input = Source {
        reader,
        file_end,
        budget: 34 * 1024 * 1024,
        boxes_left: 128,
        samples_left: 8,
        media: Vec::new(),
    };
    let [Some(moov), Some(data)] = input.fields(
        Span {
            start: 0,
            end: file_end,
        },
        [b"moov", b"mdat"],
        &[b"ftyp", b"free"],
    )?
    else {
        return Err(layout());
    };
    let (table, clock) = input.video_table(moov)?;
    let [
        Some(stsd),
        Some(stts),
        stss,
        Some(stsc),
        Some(stsz),
        Some(stco),
    ] = input.fields(
        table,
        [b"stsd", b"stts", b"stss", b"stsc", b"stsz", b"stco"],
        &[],
    )?
    else {
        return Err(layout());
    };
    let sets = input.parameter_sets(stsd)?;
    let (count, sizes) = input.sample_sizes(stsz, false, false)?;
    if count == 0 || clock != Duration::from_millis(u64::from(count) * 40) {
        return Err(layout());
    }
    input.exact(stts, [0, 1, count, 40])?;
    input.exact(stsc, [0, 1, 1, count, 1])?;
    input.exact(
        stco,
        [0, 1, u32::try_from(data.start).map_err(|_| layout())?],
    )?;
    // Absent stss marks every sample as a random access point.
    if let Some(sync) = stss {
        input.exact(sync, [0, count].into_iter().chain(1..=count))?;
    }

    let mut payload = data;
    let mut frames = Vec::with_capacity(count as usize);
    for i in 0..count {
        let size = sizes.at(i as usize)?;
        let mut sample = payload.take(u64::from(size))?;
        let expected = size as usize + sets.len();
        if expected > 4 * 1024 * 1024 {
            return Err(layout());
        }
        let mut annex = sets.clone();
        for _ in 0..2 {
            let length = input.word(&mut sample)?;
            let nal = sample.take(u64::from(length))?;
            append(&mut annex, &input.bytes(nal, 4 * 1024 * 1024)?)?;
        }
        if sample.len() != 0 || annex.len() != expected {
            return Err(invalid("unexpected bytes after HEVC sample"));
        }
        frames.push((annex, expected));
    }
    if payload.len() != 0 {
        return Err(invalid("MP4 samples do not cover the media data"));
    }
    let samples: Vec<_> = frames
        .iter()
        .enumerate()
        .map(|(i, (bytes, size))| Sample {
            annex_b: bytes,
            expected_bytes: *size,
            pts: i as i64 * 400_000,
        })
        .collect();
    dynamic::remux_hdr10plus(&samples)
}

fn append(annex: &mut Vec<u8>, nal: &[u8]) -> io::Result<()> {
    if nal.len() < 3 || nal.windows(3).any(|w| w == [0, 0, 1]) || nal.ends_with(&[0]) {
        return Err(invalid("invalid length-prefixed HEVC unit"));
    }
    annex.extend([0, 0, 0, 1]);
    annex.extend_from_slice(nal);
    Ok(())
}

impl<R: Read + Seek> Source<'_, R> {
    fn exact(&mut self, mut body: Span, expected: impl IntoIterator<Item = u32>) -> io::Result<()> {
        for word in expected {
            if self.word(&mut body)? != word {
                return Err(layout());
            }
        }
        if body.len() != 0 {
            return Err(layout());
        }
        Ok(())
    }

    fn video_table(&mut self, movie: Span) -> io::Result<(Span, Duration)> {
        let [Some(mut mvhd), Some(track)] = self.fields(movie, [b"mvhd", b"trak"], &[])? else {
            return Err(layout());
        };
        let [Some(mut tkhd), Some(media)] = self.fields(track, [b"tkhd", b"mdia"], &[])? else {
            return Err(layout());
        };
        let [Some(mut mdhd), Some(mut handler), Some(info)] =
            self.fields(media, [b"mdhd", b"hdlr", b"minf"], &[])?
        else {
            return Err(layout());
        };
        let [Some(table), Some(dinf)] = self.fields(info, [b"stbl", b"dinf"], &[b"vmhd"])? else {
            return Err(layout());
        };
        let [Some(mut dref)] = self.fields(dinf, [b"dref"], &[])? else {
            return Err(layout());
        };
        if self.read::<8>(&mut dref)? != [0, 0, 0, 0, 0, 0, 0, 1] {
            return Err(layout());
        }
        let [Some(url)] = self.fields(dref, [b"url "], &[])? else {
            return Err(layout());
        };
        self.exact(url, [1])?;
        handler.take(8)?;
        let (scale, Some(clock)) = self.timing(&mut mdhd)? else {
            return Err(layout());
        };
        if self.read::<4>(&mut handler)? != *b"vide"
            || scale.get() != 1000
            || self.timing(&mut mvhd)? != (scale, Some(clock))
            || self.word(&mut tkhd)? != 3
        {
            return Err(layout());
        }
        // The output carries no movie or track presentation transform.
        mvhd.take(16)?; // rate, volume and reserved fields after duration
        self.exact(mvhd.take(36)?, IDENTITY)?;
        tkhd.take(16)?;
        if u128::from(self.word(&mut tkhd)?) != clock.as_millis() {
            return Err(layout());
        }
        tkhd.take(16)?;
        self.exact(tkhd.take(36)?, IDENTITY)?;
        self.exact(tkhd, [3840 << 16, 2160 << 16])?;
        Ok((table, clock))
    }

    fn parameter_sets(&mut self, mut descriptions: Span) -> io::Result<Vec<u8>> {
        if self.read::<8>(&mut descriptions)? != [0, 0, 0, 0, 0, 0, 0, 1] {
            return Err(layout());
        }
        let [Some(mut entry)] = self.fields(descriptions, [b"hvc1"], &[])? else {
            return Err(layout());
        };
        if self.read::<8>(&mut entry)? != [0, 0, 0, 0, 0, 0, 0, 1] {
            return Err(layout());
        }
        entry.take(16)?;
        if self.word(&mut entry)? != (3840 << 16) | 2160 {
            return Err(layout());
        }
        entry.take(12)?;
        if self.read::<2>(&mut entry)? != [0, 1] {
            return Err(layout());
        }
        entry.take(36)?;
        let [Some(mut config), Some(color)] = self.fields(entry, [b"hvcC", b"colr"], &[])? else {
            return Err(layout());
        };
        if self.bytes(color, 11)? != b"nclx\0\x09\0\x10\0\x09\0" {
            return Err(layout());
        }
        let header = self.read::<23>(&mut config)?;
        let mut output = Vec::new();
        for kind in 32..=34 {
            if self.read::<3>(&mut config)? != [0x80 | kind, 0, 1] {
                return Err(layout());
            }
            let length = u16::from_be_bytes(self.read(&mut config)?);
            let nal = self.bytes(config.take(u64::from(length))?, u64::from(u16::MAX))?;
            if !nal.starts_with(&[kind << 1, 1]) {
                return Err(layout());
            }
            append(&mut output, &nal)?;
        }
        if config.len() != 0 {
            return Err(layout());
        }
        let nals = crate::mkv::hevc::units(&output)?;
        let expected = crate::mkv::hevc::configuration(nals.try_into().map_err(|_| layout())?)?;
        if expected[..23] != header {
            return Err(layout());
        }
        Ok(output)
    }
}
