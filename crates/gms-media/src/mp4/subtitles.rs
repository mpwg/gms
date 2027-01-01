// SPDX-License-Identifier: AGPL-3.0-or-later

//! WebVTT tracks in unfragmented MP4. ISO/IEC 14496-30:2018, 14496-12:2026.
//! <https://mp4ra.org/registered-types/codecs>
//! <https://mp4ra.org/registered-types/sample-entry-boxes>
//! <https://www.w3.org/2025/03/breakouts-day-2025/recordings/recording-14.html>
//! <https://www.w3.org/TR/webvtt1/#file-structure>

use super::{
    Source, Span, duration, invalid,
    samples::{DecodeTimes, word},
};
use crate::subtitle::Format;
use std::collections::BTreeSet;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::time::Duration;

const MAX_OUTPUT: usize = 8 * 1024 * 1024;
const MAX_SAMPLE: u64 = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    TablesOnly,
    Extract,
}

struct TrackLayout {
    number: u64,
    media: Option<Span>,
    edited: bool,
}

/// Check all track descriptions and sample tables in one file traversal.
/// This reads no mdat payload. The individual cues are checked by [extract].
pub fn exportable<R: Read + Seek>(reader: &mut R) -> io::Result<Vec<(u64, Format)>> {
    let mut source = source(reader)?;
    let mut supported = Vec::new();
    let tracks = match source.webvtt_index() {
        Err(e) if e.kind() == io::ErrorKind::Unsupported => return Ok(supported),
        result => result?,
    };
    for track in tracks {
        match source.webvtt_samples(&track, Mode::TablesOnly) {
            Ok(_) => supported.push((track.number, Format::WebVtt)),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Unsupported | io::ErrorKind::InvalidData
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(supported)
}

/// Reassemble a local, unedited wvtt track by its tkhd ID. Only the chosen
/// track's sample bytes are read. Language stays in the track metadata.
/// Limits are 16 MiB of reads, 65,536 samples, 1 MiB per sample and 8 MiB
/// of output. Unsupported timing transformations fail without partial output.
pub fn extract<R: Read + Seek>(reader: &mut R, number: u64, format: Format) -> io::Result<Vec<u8>> {
    if format != Format::WebVtt {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let mut source = source(reader)?;
    let track = source
        .webvtt_index()?
        .into_iter()
        .find(|track| track.number == number)
        .ok_or(io::ErrorKind::NotFound)?;
    source.webvtt_samples(&track, Mode::Extract)
}

fn source<R: Read + Seek>(reader: &mut R) -> io::Result<Source<'_, R>> {
    let file_end = reader.seek(SeekFrom::End(0))?;
    Ok(Source {
        reader,
        file_end,
        budget: 16 * 1024 * 1024,
        boxes_left: 200_000,
        samples_left: 65_536,
        media: Vec::new(),
    })
}

impl<R: Read + Seek> Source<'_, R> {
    fn webvtt_index(&mut self) -> io::Result<Vec<TrackLayout>> {
        let mut file = Span {
            start: 0,
            end: self.file_end,
        };
        let mut movie = None;
        while let Some((tag, body)) = self.next(&mut file)? {
            match &tag {
                b"moov" if movie.is_some() => return Err(invalid("Duplicate MP4 movie")),
                b"moov" => movie = Some(body),
                b"mdat" => self.media.push(body),
                b"moof" => return Err(io::ErrorKind::Unsupported.into()),
                _ => {}
            }
        }
        let mut movie = movie.ok_or_else(|| invalid("Missing MP4 movie"))?;
        let mut index = Vec::new();
        let mut tracks = BTreeSet::new();
        while let Some((tag, body)) = self.next(&mut movie)? {
            match &tag {
                b"mvex" => return Err(io::ErrorKind::Unsupported.into()),
                b"trak" => {
                    let track = self.track_layout(body)?;
                    if tracks.len() == 256 || !tracks.insert(track.number) {
                        return Err(invalid("Too many MP4 tracks or duplicate track ID"));
                    }
                    index.push(track);
                }
                _ => {}
            }
        }
        Ok(index)
    }

    // Track IDs are global. Defer media headers to the per-track pass so
    // unrelated timing errors don't hide a usable track.
    fn track_layout(&mut self, mut track: Span) -> io::Result<TrackLayout> {
        let mut number = None;
        let mut media = None;
        let mut edited = false;
        while let Some((tag, mut child)) = self.next(&mut track)? {
            match &tag {
                b"tkhd" => {
                    let version = self.word(&mut child)? >> 24;
                    child.take(match version {
                        0 => 8,
                        1 => 16,
                        _ => return Err(invalid("Unsupported MP4 track header version")),
                    })?;
                    let id = u64::from(self.word(&mut child)?);
                    if id == 0 || number.replace(id).is_some() {
                        return Err(invalid("Invalid MP4 track header"));
                    }
                }
                b"edts" => edited = true,
                b"mdia" if media.is_some() => return Err(invalid("Duplicate MP4 media")),
                b"mdia" => media = Some(child),
                _ => {}
            }
        }
        Ok(TrackLayout {
            number: number.ok_or_else(|| invalid("Missing MP4 track ID"))?,
            media,
            edited,
        })
    }
}

fn timestamp(time: Duration) -> String {
    let seconds = time.as_secs();
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        time.subsec_millis()
    )
}

impl<R: Read + Seek> Source<'_, R> {
    // Fail closed on boxes outside the supported profile. In particular,
    // edts and ctts could shift the entire subtitle timeline.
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
                    return Err(invalid("Duplicate MP4 subtitle field"));
                }
            } else if !ignored.contains(&&tag) {
                return Err(io::ErrorKind::Unsupported.into());
            }
        }
        Ok(fields)
    }

    fn webvtt_table(&mut self, track: &TrackLayout) -> io::Result<(Span, Span)> {
        if track.edited {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let media = track.media.ok_or_else(|| invalid("Missing MP4 media"))?;
        let [Some(header), Some(mut handler), Some(info)] =
            self.fields(media, [b"mdhd", b"hdlr", b"minf"], &[b"elng"])?
        else {
            return Err(invalid("Incomplete MP4 subtitle media"));
        };
        handler.take(8)?;
        if !matches!(&self.read(&mut handler)?, b"text" | b"subt" | b"sbtl") {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let [Some(table), references] = self.fields(
            info,
            [b"stbl", b"dinf"],
            &[b"nmhd", b"sthd", b"gmhd", b"hdlr"],
        )?
        else {
            return Err(invalid("Missing MP4 subtitle table"));
        };
        if let Some(references) = references {
            let [Some(mut list)] = self.fields(references, [b"dref"], &[])? else {
                return Err(invalid("Missing MP4 data reference"));
            };
            if self.word(&mut list)? != 0 || self.word(&mut list)? != 1 {
                return Err(io::ErrorKind::Unsupported.into());
            }
            let [Some(mut url)] = self.fields(list, [b"url "], &[])? else {
                return Err(invalid("Missing MP4 reference URL"));
            };
            if self.word(&mut url)? != 1 || url.len() != 0 {
                return Err(io::ErrorKind::Unsupported.into());
            }
        }
        Ok((header, table))
    }

    fn webvtt_header(&mut self, mut stsd: Span) -> io::Result<Vec<u8>> {
        if self.word(&mut stsd)? != 0 || self.word(&mut stsd)? != 1 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let [Some(mut entry)] = self.fields(stsd, [b"wvtt"], &[])? else {
            return Err(invalid("Missing WebVTT sample entry"));
        };
        if u64::from_be_bytes(self.read(&mut entry)?) != 1 {
            return Err(invalid("Invalid WebVTT data reference"));
        }
        let [Some(config)] = self.fields(entry, [b"vttC"], &[b"btrt"])? else {
            return Err(invalid("Missing WebVTT configuration"));
        };
        let bytes = self.bytes(config, 65_536)?;
        let header = std::str::from_utf8(&bytes)
            .map_err(|_| invalid("Invalid WebVTT header"))?
            .trim_end_matches(['\r', '\n']);
        if !(header == "WEBVTT" || header.starts_with("WEBVTT ") || header.starts_with("WEBVTT\t"))
            || header.contains(['\r', '\n', '\0'])
            || header.contains("-->")
        {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(format!("{header}\n\n").into_bytes())
    }

    fn webvtt_samples(&mut self, track: &TrackLayout, mode: Mode) -> io::Result<Vec<u8>> {
        let (mut header, table) = self.webvtt_table(track)?;
        let (scale, length) = self.timing(&mut header)?;
        header.take(4)?; // language and pre-defined
        let [
            Some(description),
            Some(times),
            Some(mapping),
            sizes,
            compact,
            offsets,
            wide,
        ] = self.fields(
            table,
            [
                b"stsd", b"stts", b"stsc", b"stsz", b"stz2", b"stco", b"co64",
            ],
            &[b"stss", b"sdtp", b"sgpd", b"sbgp"],
        )?
        else {
            return Err(invalid("Incomplete MP4 subtitle table"));
        };
        let mut output = self.webvtt_header(description)?;
        let sizes = sizes
            .xor(compact)
            .ok_or_else(|| invalid("Missing or duplicate sample sizes"))?;
        let offsets = offsets
            .xor(wide)
            .ok_or_else(|| invalid("Missing or duplicate chunk offsets"))?;
        for mut span in [times, mapping, offsets] {
            if self.word(&mut span)? != 0 {
                return Err(io::ErrorKind::Unsupported.into());
            }
        }
        let (count, sizes) = self.sample_sizes(sizes, compact.is_some(), false)?;
        let rows = self.table(times, 8)?;
        let mut times = DecodeTimes::new(&rows);
        let mut mapping = &self.table(mapping, 12)?[..];
        let stride = if wide.is_some() { 8 } else { 4 };
        let mut offsets = &self.table(offsets, stride)?[..];
        let chunks = offsets.len() as u64 / stride;
        if count == 0 || chunks == 0 || chunks > u64::from(count) || word(&mut mapping)? != 1 {
            return Err(invalid("Invalid MP4 subtitle chunk count"));
        }
        let mut next = 1;
        let mut per_chunk = 0;
        let mut index = 0;
        let mut ids = BTreeSet::new();
        let mut previous_end = 0;
        for chunk in 1..=chunks {
            if chunk == next {
                per_chunk = word(&mut mapping)?;
                if per_chunk == 0 || word(&mut mapping)? != 1 {
                    return Err(invalid("Invalid MP4 subtitle chunk mapping"));
                }
                if !mapping.is_empty() {
                    next = u64::from(word(&mut mapping)?);
                    if next <= chunk || next > chunks {
                        return Err(invalid("Unordered MP4 subtitle chunk map"));
                    }
                }
            }
            let mut payload = self.chunk_payload(&mut offsets, wide.is_some())?;
            if per_chunk > count - index || payload.start < previous_end {
                return Err(invalid("Inconsistent MP4 subtitle chunk"));
            }
            for _ in 0..per_chunk {
                let size = u64::from(sizes.at(index as usize)?);
                if !(8..=MAX_SAMPLE).contains(&size) {
                    return Err(invalid("Invalid WebVTT sample size"));
                }
                let sample = payload.take(size)?;
                let start = duration(times.advance()?, scale);
                let end = duration(times.ticks(), scale);
                if end <= start {
                    return Err(invalid("Empty MP4 subtitle interval"));
                }
                if mode == Mode::Extract {
                    self.webvtt_interval(sample, start, end, &mut ids, &mut output)?;
                }
                index += 1;
            }
            previous_end = payload.start;
        }
        if index != count
            || !times.exhausted()
            || length.is_some_and(|d| d != duration(times.ticks(), scale))
        {
            return Err(invalid("Inconsistent MP4 subtitle timeline"));
        }
        Ok(output)
    }

    fn cue_text(&mut self, span: Span, multiline: bool) -> io::Result<String> {
        let bytes = self.bytes(span, MAX_SAMPLE)?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| invalid("Invalid WebVTT encoding"))?
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        if text.is_empty()
            || text.contains('\0')
            || text.contains("-->")
            || text.starts_with('\n')
            || text.ends_with('\n')
            || text.contains("\n\n")
            || (!multiline && text.contains('\n'))
        {
            return Err(invalid("Invalid WebVTT cue text"));
        }
        Ok(text)
    }

    fn webvtt_interval(
        &mut self,
        mut sample: Span,
        start: Duration,
        end: Duration,
        ids: &mut BTreeSet<String>,
        output: &mut Vec<u8>,
    ) -> io::Result<()> {
        let mut empty = true;
        while let Some((tag, body)) = self.next(&mut sample)? {
            match &tag {
                b"vtte" if empty && sample.len() == 0 && body.len() == 0 => return Ok(()),
                b"vtte" => return Err(invalid("Invalid WebVTT gap")),
                b"vttc" => empty = false,
                _ => return Err(io::ErrorKind::Unsupported.into()),
            }
            if start.as_millis() == end.as_millis() {
                return Err(invalid("WebVTT cue shorter than timestamp precision"));
            }
            let [id, settings, Some(payload)] =
                self.fields(body, [b"iden", b"sttg", b"payl"], &[])?
            else {
                return Err(invalid("Missing WebVTT cue payload"));
            };
            if let Some(id) = id {
                let text = self.cue_text(id, false)?;
                writeln!(output, "{text}")?;
                if !ids.insert(text) {
                    return Err(invalid("Duplicate WebVTT cue identifier"));
                }
            }
            write!(output, "{} --> {}", timestamp(start), timestamp(end))?;
            if let Some(settings) = settings {
                write!(output, " {}", self.cue_text(settings, false)?)?;
            }
            write!(output, "\n{}\n\n", self.cue_text(payload, true)?)?;
            if output.len() > MAX_OUTPUT {
                return Err(invalid("WebVTT output too large"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn atom(tag: &[u8; 4], bytes: &[u8]) -> Vec<u8> {
        let length = u32::try_from(bytes.len() + 8).unwrap();
        [&length.to_be_bytes()[..], tag, bytes].concat()
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|x| x.to_be_bytes()).collect()
    }

    fn track(
        id: u32,
        language: u32,
        offset: u32,
        samples: &[(u32, Vec<u8>)],
        compact: bool,
    ) -> Vec<u8> {
        let count = samples.len() as u32;
        let duration = samples.iter().map(|(ticks, _)| ticks).sum();
        let mut tkhd = words(&[3, 0, 0, id, 0, duration]);
        tkhd.resize(84, 0);
        let mut handler = words(&[0, 0]);
        handler.extend(b"text");
        handler.resize(25, 0);
        let entry = atom(
            b"wvtt",
            &[words(&[0, 1]), atom(b"vttC", b"WEBVTT\n\n")].concat(),
        );
        let mut sizes = words(&[0, if compact { 8 } else { 0 }, count]);
        let mut offsets = words(&[0, if compact { count } else { 1 }]);
        let mut next = u64::from(offset);
        let mut times = words(&[0, count]);
        for (ticks, data) in samples {
            if compact {
                sizes.push(u8::try_from(data.len()).unwrap());
                offsets.extend(next.to_be_bytes());
                next += data.len() as u64;
            } else {
                sizes.extend(words(&[data.len() as u32]));
            }
            times.extend(words(&[1, *ticks]));
        }
        if !compact {
            offsets.extend(offset.to_be_bytes());
        }
        let table = atom(
            b"stbl",
            &[
                atom(b"stsd", &[words(&[0, 1]), entry].concat()),
                atom(b"stts", &times),
                atom(
                    b"stsc",
                    &words(&[0, 1, 1, if compact { 1 } else { count }, 1]),
                ),
                atom(if compact { b"stz2" } else { b"stsz" }, &sizes),
                atom(if compact { b"co64" } else { b"stco" }, &offsets),
                atom(b"stss", &words(&[0, 1, 1])),
            ]
            .concat(),
        );
        let dref = atom(
            b"dref",
            &[words(&[0, 1]), atom(b"url ", &words(&[1]))].concat(),
        );
        let media = atom(
            b"mdia",
            &[
                atom(b"mdhd", &words(&[0, 0, 0, 90_000, duration, language])),
                atom(b"hdlr", &handler),
                atom(b"minf", &[atom(b"dinf", &dref), table].concat()),
            ]
            .concat(),
        );
        atom(
            b"trak",
            &[atom(b"tkhd", &tkhd), media, atom(b"udta", b"")].concat(),
        )
    }

    fn movie(samples: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let ftyp = atom(b"ftyp", b"isom\0\0\0\0isommp42");
        let offset = ftyp.len() as u32 + 8;
        let english = [
            (90_000, atom(b"vtte", b"")),
            (270_000, atom(b"vttc", &atom(b"payl", b"English"))),
        ];
        let first = track(4, 0x15c7_0000, offset, &english, true);
        let mut data = [english[0].1.as_slice(), english[1].1.as_slice()].concat();
        let selected = track(17, 0x10b5_0000, offset + data.len() as u32, samples, false);
        for (_, sample) in samples {
            data.extend(sample);
        }
        let mut mvhd = words(&[0, 0, 0, 90_000, 360_000]);
        mvhd.resize(100, 0);
        [
            ftyp,
            atom(b"mdat", &data),
            atom(b"moov", &[atom(b"mvhd", &mvhd), first, selected].concat()),
        ]
        .concat()
    }

    #[test]
    fn selects_the_track_by_id_and_preserves_gaps_and_cue_settings() {
        let cue = atom(
            b"vttc",
            &[
                atom(b"iden", b"scene-1"),
                atom(b"sttg", b"align:start"),
                atom(b"payl", "Grüsse\nWelt".as_bytes()),
            ]
            .concat(),
        );
        let mut reader = Cursor::new(movie(&[
            (90_000, atom(b"vtte", b"")),
            (112_500, cue),
            (22_500, atom(b"vtte", b"")),
            (135_000, atom(b"vttc", &atom(b"payl", b"Ende"))),
        ]));
        let inspection = crate::mp4::inspect(&mut reader, 4096).unwrap();
        assert_eq!(inspection.tracks[1].language.as_deref(), Some("deu"));
        let vtt = extract(&mut reader, 17, Format::WebVtt).unwrap();
        assert_eq!(vtt, "WEBVTT\n\nscene-1\n00:00:01.000 --> 00:00:02.250 align:start\nGrüsse\nWelt\n\n00:00:02.500 --> 00:00:04.000\nEnde\n\n".as_bytes());
        assert_eq!(
            extract(&mut reader, 4, Format::WebVtt).unwrap(),
            b"WEBVTT\n\n00:00:01.000 --> 00:00:04.000\nEnglish\n\n"
        );
    }

    struct Guard {
        reader: Cursor<Vec<u8>>,
        forbidden: std::ops::Range<u64>,
    }
    impl Seek for Guard {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.reader.seek(pos)
        }
    }
    impl Read for Guard {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let offset = self.reader.position();
            if offset < self.forbidden.end && offset + output.len() as u64 > self.forbidden.start {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.reader.read(output)
        }
    }
    #[test]
    fn exportable_lists_supported_tracks_without_reading_any_media_payload() {
        let data = movie(&[(90_000, atom(b"vttc", &atom(b"payl", b"\xff")))]);
        let end = 24 + u64::from(u32::from_be_bytes(data[24..28].try_into().unwrap()));
        let mut reader = Guard {
            reader: Cursor::new(data),
            forbidden: 32..end,
        };
        assert_eq!(
            exportable(&mut reader).unwrap(),
            [(4, Format::WebVtt), (17, Format::WebVtt)]
        );
        invalid_file(reader.reader.into_inner());
    }

    #[test]
    fn exportable_skips_invalid_metadata_and_keeps_the_other_track() {
        let file = movie(&[(90_000, atom(b"vttc", &atom(b"payl", b"B")))]);
        for (old, new) in [
            (b"udta", b"edts"),
            (b"stss", b"ctts"),
            (b"wvtt", b"tx3g"),
            (b"WEBV", b"BAD "),
        ] {
            let mut changed = file.clone();
            let pos = changed.windows(4).rposition(|tag| tag == old).unwrap();
            changed[pos..pos + 4].copy_from_slice(new);
            assert_eq!(
                exportable(&mut Cursor::new(changed)).unwrap(),
                [(4, Format::WebVtt)]
            );
        }
        for (tag, offset) in [(b"stco", 8), (b"mdhd", 12)] {
            let mut damaged = file.clone();
            last_box(&mut damaged, tag)[offset..offset + 4].copy_from_slice(&0u32.to_be_bytes());
            let mut reader = Cursor::new(damaged);
            assert_eq!(exportable(&mut reader).unwrap(), [(4, Format::WebVtt)]);
            assert!(extract(&mut reader, 4, Format::WebVtt).is_ok());
        }
        assert!(
            exportable(&mut Cursor::new([file, atom(b"moof", b"")].concat()))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn reads_only_the_requested_track_and_keeps_io_failures() {
        let mut input = movie(&[(90_000, atom(b"vttc", &atom(b"payl", b"Hallo")))]);
        let start = u32::from_be_bytes(last_box(&mut input, b"stco")[8..12].try_into().unwrap());
        let mut reader = Guard {
            reader: Cursor::new(input),
            forbidden: 32..u64::from(start),
        };
        assert_eq!(
            extract(&mut reader, 17, Format::WebVtt).unwrap(),
            b"WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nHallo\n\n"
        );
        assert_eq!(
            extract(&mut reader, 4, Format::WebVtt).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn rejects_oversized_samples_and_cumulative_output() {
        let too_large = atom(b"vttc", &atom(b"payl", &vec![b'a'; 1024 * 1024]));
        invalid_file(movie(&[(90_000, too_large)]));
        let full = atom(b"vttc", &atom(b"payl", &vec![b'a'; 1024 * 1024 - 16]));
        invalid_file(movie(&vec![(45_000, full); 8]));
    }

    fn last_box<'a>(file: &'a mut [u8], name: &[u8; 4]) -> &'a mut [u8] {
        let start = file.windows(4).rposition(|tag| tag == name).unwrap();
        &mut file[start + 4..]
    }

    fn invalid_file(file: Vec<u8>) {
        let error = extract(&mut Cursor::new(file), 17, Format::WebVtt).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn refuses_inconsistent_tables_and_reads_outside_mdat_or_the_sample() {
        let sample = atom(b"vttc", &atom(b"payl", b"A"));
        let input = movie(&[(90_000, sample.clone()), (90_000, sample)]);
        for (tag, offset, value) in [
            (b"stsz", 12, 16), // one byte short, still within mdat
            (b"stsz", 16, 18), // one byte past mdat
            (b"stsz", 8, u32::MAX),
            (b"stco", 8, 24), // inside the mdat header
            (b"stts", 8, 2),  // unconsumed time run
            (b"stts", 12, 0), // zero duration
            (b"stsc", 12, 1), // unconsumed sample
            (b"stsc", 16, 2), // no second description
            (b"tkhd", 12, 4), // collides with first track
            (b"mdhd", 12, 0),
        ] {
            let mut file = input.clone();
            last_box(&mut file, tag)[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
            invalid_file(file);
        }
    }

    #[test]
    fn damaged_cues_never_return_partial_subtitles() {
        let text = atom(b"payl", b"Hi");
        for bad in [
            atom(b"vtte", b"x"),
            atom(b"vttc", b""),
            atom(b"vttc", &text.repeat(2)),
            atom(b"vttc", &atom(b"payl", b"\xff")),
            atom(b"vttc", &atom(b"payl", b"one\n\ntwo")),
            atom(
                b"vttc",
                &[atom(b"iden", b"one\ntwo"), text.clone()].concat(),
            ),
            [atom(b"vtte", b""), atom(b"vttc", &text)].concat(),
        ] {
            invalid_file(movie(&[(90_000, atom(b"vttc", &text)), (90_000, bad)]));
        }
    }

    #[test]
    fn rejects_missing_tracks_and_unsupported_layouts_and_formats() {
        let file = movie(&[(90_000, atom(b"vttc", &atom(b"payl", b"A")))]);
        let mut reader = Cursor::new(&file);
        assert_eq!(
            extract(&mut reader, 5, Format::WebVtt).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(extract(&mut reader, 17, Format::Srt).is_err());
        for (old, new) in [
            (b"wvtt", b"tx3g"),
            (b"stss", b"ctts"),
            (b"udta", b"edts"),
            (b"url ", b"urn "),
        ] {
            let mut changed = file.clone();
            let pos = changed.windows(4).rposition(|tag| tag == old).unwrap();
            changed[pos..pos + 4].copy_from_slice(new);
            assert!(extract(&mut Cursor::new(changed), 17, Format::WebVtt).is_err());
        }
        let mut fragmented = Cursor::new([file, atom(b"moof", b"")].concat());
        assert!(extract(&mut fragmented, 17, Format::WebVtt).is_err());
    }
}
