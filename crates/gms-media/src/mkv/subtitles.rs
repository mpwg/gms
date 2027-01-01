// SPDX-License-Identifier: AGPL-3.0-or-later

//! Export one Matroska subtitle track without decoding video or audio.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
};

use super::{CLUSTER, Element, INFO, Reader, TRACKS, invalid, segment, set_once};
use crate::{Kind, subtitle::Format};

const TEXT_LIMIT: usize = 8 * 1024 * 1024;
const SUP_LIMIT: usize = 64 * 1024 * 1024;
const MAX_PACKETS: usize = 65_536;

struct Layout {
    scale: u64,
    tracks: Vec<Profile>,
    clusters: Vec<Range<u64>>,
}

struct Profile {
    number: u64,
    format: Format,
    settings: Settings,
}

#[derive(Default)]
struct Settings {
    default_ns: Option<u64>,
    delay_ns: Option<u64>,
    header: Vec<u8>,
}

struct Cue {
    start_ns: u64,
    end_ns: Option<u64>,
    data: Vec<u8>,
    extra: Vec<u8>,
}

/// List enabled subtitle profiles in track order. Only inspect headers
/// (16 MiB, 262,144 elements). Individual packets are checked by extract.
pub fn exportable<R: Read + Seek>(reader: &mut R) -> io::Result<Vec<(u64, Format)>> {
    let (_, layout) = layout(reader, None)?;
    if layout.clusters.is_empty() {
        return Ok(Vec::new());
    }
    Ok(layout
        .tracks
        .into_iter()
        .map(|t| (t.number, t.format))
        .collect())
}

fn layout<R: Read + Seek>(
    reader: &mut R,
    requested: Option<u64>,
) -> io::Result<(Reader<'_, R>, Layout)> {
    let mut file = 0..reader.seek(SeekFrom::End(0))?;
    reader.rewind()?;
    let mut input = if requested.is_some() {
        Reader::with_limits(reader, 96 * 1024 * 1024, 2_000_000)
    } else {
        Reader::new(reader, 16 * 1024 * 1024)
    };
    let mut segment = segment(&mut input, &mut file)?;
    if !file.is_empty() {
        return Err(invalid("expected one Matroska segment"));
    }
    let mut scale = None;
    let mut tracks = None;
    let mut clusters = Vec::new();
    while let Some(mut item) = input.next(&mut segment.data)? {
        match item.id {
            INFO => {
                while let Some(field) = input.next(&mut item.data)? {
                    if field.id == 0x2ad7b1 {
                        set_once(&mut scale, input.uint(&field)?)?;
                    }
                }
            }
            TRACKS => set_once(&mut tracks, input.subtitle_tracks(item.data, requested)?)?,
            CLUSTER if item.data.is_empty() => (),
            CLUSTER if clusters.len() < MAX_PACKETS => clusters.push(item.data),
            CLUSTER => return Err(invalid("too many Matroska clusters")),
            _ => (),
        }
    }
    let tracks = tracks.ok_or_else(|| invalid("missing Matroska tracks"))?;
    let scale = scale.unwrap_or(1_000_000);
    if scale == 0 {
        return Err(invalid("zero Matroska TimestampScale"));
    }
    Ok((
        input,
        Layout {
            scale,
            tracks,
            clusters,
        },
    ))
}

/// Read a single subtitle TrackNumber from the beginning of a Matroska file.
/// Limit the scan to 96 MiB of reads and two million EBML elements. Skip
/// foreign payloads by seeking. Output is bounded to 8 MiB of UTF-8 text or
/// 64 MiB of SUP. Lacing, content encodings and non-unit track scales are
/// unsupported. No partial stream is returned on errors.
pub fn extract<R: Read + Seek>(reader: &mut R, number: u64, format: Format) -> io::Result<Vec<u8>> {
    let (mut input, layout) = layout(reader, Some(number))?;
    let settings = layout
        .tracks
        .into_iter()
        .find(|t| t.format == format)
        .ok_or_else(|| invalid("unsupported or missing subtitle track"))?
        .settings;
    let mut cues = Vec::new();
    let mut remaining = if format == Format::Pgs {
        SUP_LIMIT
    } else {
        TEXT_LIMIT
    };
    for mut cluster in layout.clusters {
        let mut timestamp = None;
        while let Some(field) = input.next(&mut cluster)? {
            let block = match field.id {
                0xe7 => {
                    set_once(&mut timestamp, input.uint(&field)?)?;
                    continue;
                }
                0xa3 => input.subtitle_block(field, number)?,
                0xa0 => input.subtitle_group(field.data, number, format)?,
                0xaf | 0x1f43b675 => return Err(invalid("unsupported cluster content")),
                _ => continue,
            };
            if let Some(block) = block {
                if cues.len() >= MAX_PACKETS {
                    return Err(invalid("too many subtitle blocks"));
                }
                remaining = remaining
                    .checked_sub(block.data.len() + block.extra.len())
                    .ok_or_else(|| invalid("subtitle payload budget exhausted"))?;
                let base =
                    timestamp.ok_or_else(|| invalid("missing preceding Cluster Timestamp"))?;
                cues.push(block.timed(base, layout.scale, &settings)?);
            }
        }
    }
    if cues.is_empty() {
        return Err(invalid("no blocks for subtitle track"));
    }
    match format {
        Format::Pgs => sup(&cues),
        Format::Ass => ass(settings.header, &cues),
        Format::Srt | Format::WebVtt => {
            cues.sort_by_key(|cue| cue.start_ns);
            captions(format, settings.header, &cues)
        }
    }
}

struct Block {
    offset: i16,
    duration: Option<u64>,
    data: Vec<u8>,
    extra: Vec<u8>,
}

impl Block {
    // RFC 9559 §11.2. DefaultDuration and CodecDelay are in nanoseconds.
    // Only the signed Block offset and BlockDuration use Track Ticks.
    fn timed(self, base: u64, scale: u64, settings: &Settings) -> io::Result<Cue> {
        let start_ns = base
            .checked_add_signed(i64::from(self.offset))
            .and_then(|ticks| ticks.checked_mul(scale))
            .and_then(|ns| ns.checked_sub(settings.delay_ns.unwrap_or(0)))
            .ok_or_else(|| invalid("invalid subtitle timestamp"))?;
        let length = match self.duration {
            Some(ticks) => Some(
                ticks
                    .checked_mul(scale)
                    .ok_or_else(|| invalid("subtitle duration overflow"))?,
            ),
            None => settings.default_ns,
        };
        let end_ns = length
            .map(|ns| {
                start_ns
                    .checked_add(ns)
                    .filter(|_| ns > 0)
                    .ok_or_else(|| invalid("invalid subtitle duration"))
            })
            .transpose()?;
        Ok(Cue {
            start_ns,
            end_ns,
            data: self.data,
            extra: self.extra,
        })
    }
}

impl<R: Read + Seek> Reader<'_, R> {
    fn subtitle_tracks(
        &mut self,
        mut tracks: Range<u64>,
        requested: Option<u64>,
    ) -> io::Result<Vec<Profile>> {
        let mut seen = BTreeSet::new();
        let mut profiles = Vec::new();
        while let Some(entry) = self.next(&mut tracks)? {
            if entry.id != 0xae {
                continue;
            }
            let track = self.track(entry.data.clone())?;
            if !seen.insert(track.number) || seen.len() > 256 {
                return Err(invalid("duplicate or excessive Matroska tracks"));
            }
            if track.kind != Kind::Subtitle
                || track.enabled != Some(true)
                || requested.is_some_and(|number| number != track.number)
            {
                continue;
            }
            let format = match track.codec.as_deref() {
                Some("S_TEXT/UTF8") => Format::Srt,
                Some("S_TEXT/ASS") => Format::Ass,
                Some("S_TEXT/WEBVTT") => Format::WebVtt,
                Some("S_HDMV/PGS") => Format::Pgs,
                _ => continue,
            };
            if let Some(settings) = self.subtitle_settings(entry.data, format)? {
                profiles.push(Profile {
                    number: track.number,
                    format,
                    settings,
                });
            }
        }
        Ok(profiles)
    }

    fn subtitle_settings(
        &mut self,
        mut entry: Range<u64>,
        format: Format,
    ) -> io::Result<Option<Settings>> {
        let mut settings = Settings::default();
        let mut private = None;
        let mut track_scale = None;
        while let Some(field) = self.next(&mut entry)? {
            match field.id {
                0x23e383 => set_once(&mut settings.default_ns, self.uint(&field)?)?,
                0x56aa => set_once(&mut settings.delay_ns, self.uint(&field)?)?,
                0x63a2 if field.len() > 1024 * 1024 => return Ok(None),
                0x63a2 => set_once(&mut private, self.subtitle_bytes(field.len())?)?,
                0x23314f => set_once(&mut track_scale, self.float(&field)?)?,
                0x537f | 0x6d80 | 0xe2 => return Ok(None),
                _ => (),
            }
        }
        if settings.default_ns == Some(0) || track_scale.unwrap_or(1.0) != 1.0 {
            return Ok(None);
        }
        let private = private.unwrap_or_default();
        let header = match format {
            Format::Srt | Format::Pgs if private.is_empty() => Ok(Vec::new()),
            Format::Srt | Format::Pgs => return Ok(None),
            Format::Ass => ass_header(&private),
            Format::WebVtt => webvtt_header(&private),
        };
        // A bad codec header excludes only this profile. EBML and read
        // errors above still invalidate the whole structural scan.
        let Ok(header) = header else { return Ok(None) };
        settings.header = header;
        Ok(Some(settings))
    }

    fn subtitle_bytes(&mut self, length: u64) -> io::Result<Vec<u8>> {
        if length > 1024 * 1024 {
            return Err(invalid("subtitle packet exceeds 1 MiB"));
        }
        let mut data = vec![0; length as usize];
        self.read(&mut data)?;
        Ok(data)
    }

    fn subtitle_block(&mut self, field: Element, number: u64) -> io::Result<Option<Block>> {
        let (encoded, marker) = self.vint(field.data.end, 8)?;
        let width = u64::from(marker.trailing_zeros() / 7);
        if encoded == marker || field.len() < width + 3 {
            return Err(invalid("invalid Matroska block header"));
        }
        if encoded - marker != number {
            return Ok(None);
        }
        let mut header = [0; 3];
        self.read(&mut header)?;
        let allowed = if field.id == 0xa3 { 0x81 } else { 0 };
        if header[2] & !allowed != 0 {
            return Err(invalid("unsupported subtitle block flags or lacing"));
        }
        let data = self.subtitle_bytes(field.len() - width - 3)?;
        if data.is_empty() {
            return Err(invalid("empty subtitle packet"));
        }
        Ok(Some(Block {
            offset: i16::from_be_bytes([header[0], header[1]]),
            duration: None,
            data,
            extra: Vec::new(),
        }))
    }

    fn subtitle_group(
        &mut self,
        mut group: Range<u64>,
        number: u64,
        format: Format,
    ) -> io::Result<Option<Block>> {
        let mut block = None;
        let mut duration = None;
        let mut additions = None;
        let mut unsupported = false;
        while let Some(field) = self.next(&mut group)? {
            match field.id {
                0xa1 => set_once(&mut block, self.subtitle_block(field, number)?)?,
                0x9b => set_once(&mut duration, self.uint(&field)?)?,
                0x75a1 => set_once(&mut additions, field.data)?,
                0xa4 | 0x75a2 | 0x8e | 0xfd => unsupported = true,
                _ => (),
            }
        }
        let Some(mut block) = block.ok_or_else(|| invalid("missing Block"))? else {
            return Ok(None);
        };
        if unsupported || (additions.is_some() && format != Format::WebVtt) {
            return Err(invalid("unsupported subtitle block metadata"));
        }
        block.duration = duration;
        if let Some(additions) = additions {
            block.extra = self.webvtt_addition(additions)?;
        }
        Ok(Some(block))
    }

    fn webvtt_addition(&mut self, mut additions: Range<u64>) -> io::Result<Vec<u8>> {
        let mut more = None;
        while let Some(entry) = self.next(&mut additions)? {
            if entry.id == 0xa6 {
                set_once(&mut more, entry.data)?;
            }
        }
        let mut fields = more.ok_or_else(|| invalid("missing WebVTT BlockMore"))?;
        let mut id = None;
        let mut data = None;
        while let Some(field) = self.next(&mut fields)? {
            match field.id {
                0xee => set_once(&mut id, self.uint(&field)?)?,
                0xa5 => set_once(&mut data, self.subtitle_bytes(field.len())?)?,
                _ => (),
            }
        }
        if id.unwrap_or(1) != 1 {
            return Err(invalid("unsupported WebVTT BlockAddID"));
        }
        data.ok_or_else(|| invalid("missing WebVTT BlockAdditional"))
    }
}

fn utf8(data: &[u8]) -> io::Result<&str> {
    str::from_utf8(data)
        .ok()
        .filter(|s| !s.contains('\0'))
        .ok_or_else(|| invalid("invalid UTF-8 subtitle data"))
}

fn interval(cue: &Cue, format: Format) -> io::Result<(u64, u64)> {
    let tick = if format == Format::Ass {
        10_000_000
    } else {
        1_000_000
    };
    let round = |ns: u64| ns / tick + u64::from(ns % tick >= tick / 2);
    let start = round(cue.start_ns);
    let end = round(
        cue.end_ns
            .ok_or_else(|| invalid("subtitle duration required"))?,
    );
    if start == end {
        return Err(invalid("subtitle duration below output resolution"));
    }
    Ok((start, end))
}

fn stamp(value: u64, format: Format) -> String {
    let units = if format == Format::Ass { 100 } else { 1_000 };
    let s = value / units;
    let (h, m, s, f) = (s / 3600, s / 60 % 60, s % 60, value % units);
    match format {
        Format::Ass => format!("{h}:{m:02}:{s:02}.{f:02}"),
        Format::Srt => format!("{h:02}:{m:02}:{s:02},{f:03}"),
        _ => format!("{h:02}:{m:02}:{s:02}.{f:03}"),
    }
}

// https://www.w3.org/TR/webvtt1/ §§4.1, 4.2.2. Hours are optional.
fn vtt_millis(raw: &str) -> Option<u64> {
    let (clock, fraction) = raw.rsplit_once('.')?;
    let (prefix, seconds) = clock.rsplit_once(':')?;
    let (hours, minutes) = prefix.split_once(':').unwrap_or(("00", prefix));
    if hours.len() < 2
        || minutes.len() != 2
        || seconds.len() != 2
        || fraction.len() != 3
        || ![hours, minutes, seconds, fraction]
            .iter()
            .all(|s| s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let m = minutes.parse::<u64>().ok().filter(|&n| n < 60)?;
    let s = seconds.parse::<u64>().ok().filter(|&n| n < 60)?;
    let ms = fraction.parse::<u64>().ok()?;
    hours
        .parse::<u64>()
        .ok()?
        .checked_mul(3_600_000)?
        .checked_add((m * 60 + s) * 1000 + ms)
}

// Matroska stores cue timestamps relative to the Block's timestamp.
fn webvtt_text(out: &mut Vec<u8>, text: &str, start: u64, end: u64) -> io::Result<()> {
    let mut previous = start;
    let mut parts = text.split('<');
    out.extend(parts.next().unwrap_or_default().as_bytes());
    for part in parts {
        out.push(b'<');
        if part.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            let (time, rest) = part
                .split_once('>')
                .ok_or_else(|| invalid("missing WebVTT timestamp end"))?;
            previous = vtt_millis(time)
                .and_then(|offset| start.checked_add(offset))
                .filter(|&absolute| previous < absolute && absolute < end)
                .ok_or_else(|| invalid("invalid WebVTT inline timestamp"))?;
            write!(out, "{}>{rest}", stamp(previous, Format::WebVtt))?;
        } else {
            out.extend(part.as_bytes());
        }
    }
    Ok(())
}

fn check_size(bytes: &[u8], limit: usize) -> io::Result<()> {
    if bytes.len() > limit {
        return Err(invalid("subtitle output too large"));
    }
    Ok(())
}

fn webvtt_header(private: &[u8]) -> io::Result<Vec<u8>> {
    let header = utf8(private)?.trim_end_matches(['\r', '\n']);
    let header = if header.is_empty() { "WEBVTT" } else { header };
    if !header
        .strip_prefix("WEBVTT")
        .is_some_and(|tail| tail.is_empty() || tail.starts_with([' ', '\t', '\r', '\n']))
        || header.contains("-->")
        || header.contains("X-TIMESTAMP-MAP")
    {
        return Err(invalid("invalid WebVTT header"));
    }
    Ok(format!("{header}\n\n").into_bytes())
}

fn captions(format: Format, mut out: Vec<u8>, cues: &[Cue]) -> io::Result<Vec<u8>> {
    for (index, cue) in cues.iter().enumerate() {
        let (start, end) = interval(cue, format)?;
        let text = utf8(&cue.data)?.replace("\r\n", "\n");
        let text = text.trim_end_matches('\n');
        if text.is_empty() || text.contains('\r') || text.lines().any(str::is_empty) {
            return Err(invalid("invalid caption text"));
        }
        let mut settings = "";
        if format == Format::Srt {
            writeln!(out, "{}", index + 1)?;
        } else {
            let extra = utf8(&cue.extra)?;
            if text.contains("-->") || extra.contains("-->") || extra.contains('\r') {
                return Err(invalid("invalid WebVTT cue"));
            }
            let mut fields = extra.splitn(3, '\n');
            settings = fields.next().unwrap_or_default();
            let identifier = fields.next().unwrap_or_default();
            let comments = fields.next().unwrap_or_default().trim_end_matches('\n');
            if !comments.is_empty() {
                if !comments.starts_with("NOTE") {
                    return Err(invalid("unsupported WebVTT comments"));
                }
                writeln!(out, "{comments}\n")?;
            }
            if !identifier.is_empty() {
                writeln!(out, "{identifier}")?;
            }
        }
        write!(out, "{} --> {}", stamp(start, format), stamp(end, format))?;
        if !settings.is_empty() {
            write!(out, " {settings}")?;
        }
        out.push(b'\n');
        if format == Format::WebVtt {
            webvtt_text(&mut out, text, start, end)?;
        } else {
            out.extend(text.as_bytes());
        }
        out.extend(b"\n\n");
        check_size(&out, TEXT_LIMIT)?;
    }
    Ok(out)
}

fn ass_header(private: &[u8]) -> io::Result<Vec<u8>> {
    const FIELDS: &str =
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text";
    let header = utf8(private)?.trim_start_matches('\u{feff}');
    if header.lines().next() != Some("[Script Info]") {
        return Err(invalid("missing ASS script header"));
    }
    let mut out = Vec::new();
    let mut events = false;
    for line in header.lines() {
        if events {
            let format = line.replace(' ', "");
            if !line.trim().is_empty()
                && !line.starts_with(';')
                && !format.eq_ignore_ascii_case(&FIELDS.replace(' ', ""))
            {
                return Err(invalid("unsupported ASS event header"));
            }
        } else if line.trim().eq_ignore_ascii_case("[Events]") {
            events = true;
        } else {
            writeln!(out, "{line}")?;
        }
    }
    writeln!(out, "[Events]\n{FIELDS}")?;
    Ok(out)
}

fn ass(mut out: Vec<u8>, cues: &[Cue]) -> io::Result<Vec<u8>> {
    let mut order = BTreeMap::new();
    for cue in cues {
        let packet = utf8(&cue.data)?;
        let (index, fields) = packet
            .split_once(',')
            .ok_or_else(|| invalid("missing ASS ReadOrder"))?;
        let index = index
            .parse::<u64>()
            .map_err(|_| invalid("invalid ASS ReadOrder"))?;
        if packet.contains(['\n', '\r']) || order.insert(index, (cue, fields)).is_some() {
            return Err(invalid("ambiguous ASS dialogue order"));
        }
    }
    for (cue, fields) in order.into_values() {
        let (start, end) = interval(cue, Format::Ass)?;
        let (layer, rest) = fields
            .split_once(',')
            .ok_or_else(|| invalid("missing ASS layer"))?;
        if layer.parse::<i32>().is_err() || rest.splitn(7, ',').count() != 7 {
            return Err(invalid("invalid ASS dialogue fields"));
        }
        writeln!(
            out,
            "Dialogue: {layer},{},{},{rest}",
            stamp(start, Format::Ass),
            stamp(end, Format::Ass)
        )?;
        check_size(&out, TEXT_LIMIT)?;
    }
    Ok(out)
}

fn sup(cues: &[Cue]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut segments = 0;
    for (index, cue) in cues.iter().enumerate() {
        let next = cues.get(index + 1).map(|c| c.start_ns);
        if next.is_some_and(|time| time < cue.start_ns)
            || cue.end_ns.is_some() && cue.end_ns != next
        {
            return Err(invalid("unsupported PGS display interval"));
        }
        let ticks = (u128::from(cue.start_ns) * 90_000 + 500_000_000) / 1_000_000_000;
        let pts = u32::try_from(ticks).map_err(|_| invalid("SUP timestamp overflow"))?;
        let mut data = cue.data.as_slice();
        while !data.is_empty() {
            let header = data
                .first_chunk::<3>()
                .ok_or_else(|| invalid("truncated PGS header"))?;
            let length = usize::from(u16::from_be_bytes([header[1], header[2]]));
            segments += 1;
            if segments > 262_144 || !matches!((header[0], length), (0x14..=0x17, 1..) | (0x80, 0))
            {
                return Err(invalid("invalid PGS segment"));
            }
            let (segment, rest) = data
                .split_at_checked(length + 3)
                .ok_or_else(|| invalid("truncated PGS payload"))?;
            out.extend(b"PG");
            out.extend(pts.to_be_bytes());
            out.extend([0; 4]); // No separate decoding timestamp in Matroska.
            out.extend(segment);
            check_size(&out, SUP_LIMIT)?;
            data = rest;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // Synthetic Matroska v4, RFC 8794 §§4-7, RFC 9559 §§5, 10-11.
    // https://www.matroska.org/technical/subtitles.html
    fn element(id: u32, data: impl AsRef<[u8]>) -> Vec<u8> {
        let data = data.as_ref();
        let mut bytes: Vec<_> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        bytes.extend((0x1000_0000 | data.len() as u32).to_be_bytes());
        bytes.extend(data);
        bytes
    }

    fn track(number: u8, kind: u8, codec: &str, extra: Vec<u8>) -> Vec<u8> {
        element(
            0xae,
            [
                element(0xd7, [number]),
                element(0x73c5, [number]),
                element(0x83, [kind]),
                element(0x86, codec),
                extra,
            ]
            .concat(),
        )
    }

    fn document(scale: u64, tracks: Vec<u8>, blocks: Vec<u8>) -> Cursor<Vec<u8>> {
        let header = element(
            0x1a45dfa3,
            [
                element(0x4282, "matroska"),
                element(0x4287, [4]),
                element(0x4285, [2]),
            ]
            .concat(),
        );
        let info = element(
            0x1549a966,
            [
                element(0x2ad7b1, scale.to_be_bytes()),
                element(0x4d80, "GMS"),
                element(0x5741, "GMS"),
            ]
            .concat(),
        );
        let cluster = element(
            0x1f43b675,
            [element(0xe7, 600_u16.to_be_bytes()), blocks].concat(),
        );
        Cursor::new(
            [
                header,
                element(
                    0x18538067,
                    [info, element(0x1654ae6b, tracks), cluster].concat(),
                ),
            ]
            .concat(),
        )
    }

    fn block(number: u8, offset: i16, bytes: &[u8]) -> Vec<u8> {
        let mut data = if number < 127 {
            vec![0x80 | number]
        } else {
            vec![0x40, number]
        };
        data.extend(offset.to_be_bytes());
        data.push(0);
        data.extend(bytes);
        data
    }

    fn group(number: u8, offset: i16, bytes: &[u8], duration: u16) -> Vec<u8> {
        element(
            0xa0,
            [
                element(0xa1, block(number, offset, bytes)),
                element(0x9b, duration.to_be_bytes()),
            ]
            .concat(),
        )
    }

    #[test]
    fn exportable_checks_enabled_profiles_without_reading_cluster_payloads() -> io::Result<()> {
        let tracks = [
            track(1, 1, "S_TEXT/UTF8", vec![]),
            track(2, 17, "S_TEXT/UTF8", element(0xb9, [0])),
            track(3, 17, "S_TEXT/ASS", element(0x63a2, "invalid header")),
            track(4, 17, "S_TEXT/UTF8", element(0x6d80, [])),
            track(5, 17, "S_TEXT/ASS", element(0x63a2, "[Script Info]")),
            track(6, 17, "S_TEXT/WEBVTT", element(0x63a2, "WEBVTT")),
            track(7, 17, "S_TEXT/UTF8", element(0x23e383, [0])),
            track(8, 17, "S_HDMV/PGS", vec![]),
            track(9, 17, "S_TEXT/WEBVTT", element(0x63a2, "WRONG")),
            track(10, 17, "S_HDMV/PGS", element(0x63a2, "unsupported")),
            track(11, 17, "S_VOBSUB", vec![]),
            track(
                12,
                17,
                "S_TEXT/UTF8",
                element(0x23314f, 0.5_f32.to_be_bytes()),
            ),
            track(13, 17, "S_TEXT/UTF8", element(0xb9, [1])),
        ]
        .concat();
        let mut input = document(1_000_000, tracks, vec![0; 4096]);
        let cluster_start = input.get_ref().len() as u64 - 4096 - 7;
        assert_eq!(
            exportable(&mut input)?,
            [
                (5, Format::Ass),
                (6, Format::WebVtt),
                (8, Format::Pgs),
                (13, Format::Srt)
            ]
        );
        assert!(input.position() <= cluster_start);
        assert!(extract(&mut input, 13, Format::Srt).is_err());
        Ok(())
    }

    #[test]
    fn disabled_tracks_are_neither_listed_nor_exported() -> io::Result<()> {
        let mut input = document(
            1_000_000,
            track(1, 17, "S_TEXT/UTF8", element(0xb9, [0])),
            group(1, 0, b"Hidden", 400),
        );
        assert!(exportable(&mut input)?.is_empty());
        assert!(extract(&mut input, 1, Format::Srt).is_err());
        Ok(())
    }

    #[test]
    fn exportable_requires_clusters_and_unambiguous_track_numbers() -> io::Result<()> {
        let entry = track(1, 17, "S_TEXT/UTF8", vec![]);
        let mut input = document(1_000_000, [entry.clone(), entry.clone()].concat(), vec![]);
        assert!(exportable(&mut input).is_err());
        let mut no_clusters = Cursor::new(
            [
                element(0x1a45dfa3, element(0x4282, "matroska")),
                element(0x18538067, element(0x1654ae6b, entry)),
            ]
            .concat(),
        );
        assert!(exportable(&mut no_clusters)?.is_empty());
        Ok(())
    }

    #[test]
    fn srt_uses_exact_track_number_and_scaled_signed_block_timestamps() -> io::Result<()> {
        let tracks = [
            track(1, 17, "S_TEXT/UTF8", vec![]),
            track(129, 17, "S_TEXT/UTF8", vec![]),
        ]
        .concat();
        let mut source = document(
            2_000_000,
            tracks,
            [
                group(1, 0, b"Other track", 100),
                group(129, -100, "Vue\nsur la mer".as_bytes(), 625),
                group(129, 900, "Île".as_bytes(), 500),
            ]
            .concat(),
        );
        assert_eq!(extract(&mut source, 129, Format::Srt)?,
            "1\n00:00:01,000 --> 00:00:02,250\nVue\nsur la mer\n\n2\n00:00:03,000 --> 00:00:04,000\nÎle\n\n".as_bytes());
        Ok(())
    }

    #[test]
    fn ass_restores_read_order_layers_and_centiseconds_in_the_original_script() -> io::Result<()> {
        let header = "[Script Info]\r\nScriptType: v4.00+\r\n[V4+ Styles]\r\n[Events]\r\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\n";
        let mut input = document(
            1_000_000,
            track(5, 17, "S_TEXT/ASS", element(0x63a2, header)),
            [
                group(5, -100, b"8,1,Default,,0,0,0,,Two, with a comma", 1250),
                group(5, 900, br"4,2,Default,M,1,2,3,,One\Nline", 220),
            ]
            .concat(),
        );
        let text = String::from_utf8(extract(&mut input, 5, Format::Ass)?).unwrap();
        assert_eq!(
            text.replace("\r\n", "\n"),
            concat!(
                "[Script Info]\nScriptType: v4.00+\n[V4+ Styles]\n[Events]\n",
                "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
                "Dialogue: 2,0:00:01.50,0:00:01.72,Default,M,1,2,3,,One\\Nline\n",
                "Dialogue: 1,0:00:00.50,0:00:01.75,Default,,0,0,0,,Two, with a comma\n"
            )
        );
        Ok(())
    }

    #[test]
    fn webvtt_restores_global_blocks_identifiers_comments_and_settings() -> io::Result<()> {
        let header = element(0x63a2, "WEBVTT\n\nNOTE global");
        let more = element(
            0xa6,
            [
                element(0xee, [1]),
                element(0xa5, "align:start\nharbor\nNOTE local"),
            ]
            .concat(),
        );
        let cue = element(
            0xa0,
            [
                element(0x75a1, more),
                element(0x9b, 2500_u16.to_be_bytes()),
                element(0xa1, block(3, 400, b"Red\n<b>Sky</b>")),
            ]
            .concat(),
        );
        let mut input = document(1_000_000, track(3, 17, "S_TEXT/WEBVTT", header), cue);
        assert_eq!(extract(&mut input,3,Format::WebVtt)?,
            b"WEBVTT\n\nNOTE global\n\nNOTE local\n\nharbor\n00:00:01.000 --> 00:00:03.500 align:start\nRed\n<b>Sky</b>\n\n");
        Ok(())
    }

    #[test]
    fn webvtt_restores_inline_times_within_the_cue() -> io::Result<()> {
        let track = track(1, 17, "S_TEXT/WEBVTT", element(0x63a2, "WEBVTT"));
        let mut input = document(
            1_000_000,
            track.clone(),
            group(1, 400, b"<b>One</b><00:00.500>Two<00:00:01.100>Three", 1200),
        );
        assert_eq!(
            extract(&mut input, 1, Format::WebVtt)?,
            concat!(
                "WEBVTT\n\n00:00:01.000 --> 00:00:02.200\n",
                "<b>One</b><00:00:01.500>Two<00:00:02.100>Three\n\n"
            )
            .as_bytes()
        );
        for text in [
            "A<00:00.000>B",
            "A<00:01.200>B",
            "A<00:01.000>B<00:00.900>C",
            "A<00:60.000>B",
            "A<00:00.5>B",
            "A<18446744073709551615:00:00.000>B",
        ] {
            let mut input = document(
                1_000_000,
                track.clone(),
                group(1, 400, text.as_bytes(), 1200),
            );
            assert!(extract(&mut input, 1, Format::WebVtt).is_err());
        }
        Ok(())
    }

    #[test]
    fn webvtt_never_joins_fields_from_distinct_block_additions() {
        let extras = [
            element(0xa6, element(0xee, [1])),
            element(0xa6, element(0xa5, "align:start\nharbor\n")),
        ]
        .concat();
        let cue = element(
            0xa0,
            [
                element(0x75a1, extras),
                element(0x9b, [100]),
                element(0xa1, block(1, 0, b"Sky")),
            ]
            .concat(),
        );
        let mut input = document(1_000_000, track(1, 17, "S_TEXT/WEBVTT", vec![]), cue);
        assert!(extract(&mut input, 1, Format::WebVtt).is_err());
    }

    #[test]
    fn simple_blocks_use_nanosecond_default_duration_and_codec_delay() -> io::Result<()> {
        let settings = [
            element(0x23e383, 250_000_000_u32.to_be_bytes()),
            element(0x56aa, 10_000_000_u32.to_be_bytes()),
        ]
        .concat();
        let mut input = document(
            2_000_000,
            track(3, 17, "S_TEXT/UTF8", settings),
            element(0xa3, block(3, -95, b"Time")),
        );
        assert_eq!(
            extract(&mut input, 3, Format::Srt)?,
            b"1\n00:00:01,000 --> 00:00:01,250\nTime\n\n"
        );
        Ok(())
    }

    // SUP framing. Two segments at 90,000 ticks (0x15f90). The source has no DTS.
    // https://blog.thescorpius.com/index.php/2017/07/15/presentation-graphic-stream-sup-files-bluray-subtitle-format/
    #[test]
    fn pgs_writes_a_sup_time_header_per_segment() -> io::Result<()> {
        let pcs = [
            0x16, 0, 11, 0x07, 0x80, 0x04, 0x38, 0x10, 0, 0, 0x80, 0, 0, 0,
        ];
        let end = [0x80, 0, 0];
        let mut input = document(
            1_000_000,
            track(8, 17, "S_HDMV/PGS", vec![]),
            [
                element(0xa3, block(8, 400, &pcs)),
                element(0xa3, block(8, 400, &end)),
            ]
            .concat(),
        );
        let prefix: &[u8] = &[b'P', b'G', 0, 1, 0x5f, 0x90, 0, 0, 0, 0];
        assert_eq!(
            extract(&mut input, 8, Format::Pgs)?,
            [prefix, &pcs, prefix, &end].concat()
        );
        Ok(())
    }

    #[test]
    fn refuses_incomplete_pgs_and_duplicate_ass_read_order() {
        let pgs = track(1, 17, "S_HDMV/PGS", vec![]);
        for cue in [
            element(0xa3, block(1, 0, &[0x16, 0, 11, 0])),
            element(0xa3, block(1, 0, &[0xff, 0, 0])),
            group(1, 0, &[0x80, 0, 0], 50),
        ] {
            let mut input = document(1_000_000, pgs.clone(), cue);
            assert!(extract(&mut input, 1, Format::Pgs).is_err());
        }
        let ass = track(1, 17, "S_TEXT/ASS", element(0x63a2, "[Script Info]"));
        let cues = [
            group(1, 0, b"1,0,Default,,0,0,0,,Day", 500),
            group(1, 500, b"1,0,Default,,0,0,0,,Night", 500),
        ]
        .concat();
        let mut input = document(1_000_000, ass, cues);
        assert!(extract(&mut input, 1, Format::Ass).is_err());
    }

    #[test]
    fn foreign_video_is_skipped_without_reading_its_payload() -> io::Result<()> {
        struct Meter {
            file: Cursor<Vec<u8>>,
            read: usize,
        }
        impl Read for Meter {
            fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
                let n = self.file.read(data)?;
                self.read += n;
                Ok(n)
            }
        }
        impl Seek for Meter {
            fn seek(&mut self, from: std::io::SeekFrom) -> io::Result<u64> {
                self.file.seek(from)
            }
        }
        let mut input = Meter {
            file: document(
                1_000_000,
                [
                    track(1, 1, "V_MPEG4/ISO/AVC", vec![]),
                    track(7, 17, "S_TEXT/UTF8", vec![]),
                ]
                .concat(),
                [
                    element(0xa3, block(1, 0, &vec![0; 2_000_000])),
                    group(7, 0, b"Text", 400),
                ]
                .concat(),
            ),
            read: 0,
        };
        assert_eq!(
            extract(&mut input, 7, Format::Srt)?,
            b"1\n00:00:00,600 --> 00:00:01,000\nText\n\n"
        );
        assert!(input.read < 1024);
        Ok(())
    }

    #[test]
    fn refuses_wrong_track_codec_compression_and_ambiguous_or_malformed_timing() {
        let entry = track(1, 17, "S_TEXT/UTF8", vec![]);
        let cue = group(1, 0, b"A", 100);
        let mut laced = block(1, 0, b"A");
        laced[3] = 2;
        for mut input in [
            document(0, entry.clone(), cue.clone()),
            document(u64::MAX, entry.clone(), cue.clone()),
            document(
                1_000_000,
                [entry.clone(), entry.clone()].concat(),
                cue.clone(),
            ),
            document(1_000_000, track(1, 1, "S_TEXT/UTF8", vec![]), cue.clone()),
            document(1_000_000, track(1, 17, "S_TEXT/ASS", vec![]), cue.clone()),
            document(
                1_000_000,
                track(1, 17, "S_TEXT/UTF8", element(0x6d80, [])),
                cue.clone(),
            ),
            document(1_000_000, entry.clone(), group(1, -601, b"A", 100)),
            document(1_000_000, entry.clone(), group(1, 0, b"A", 0)),
            document(1_000_000, entry.clone(), group(1, 0, b"\xff", 100)),
            document(1_000_000, entry.clone(), group(2, 0, b"A", 100)),
            document(
                1_000_000,
                entry.clone(),
                element(0xa3, block(1, 0, b"No duration")),
            ),
            document(
                1_000_000,
                entry.clone(),
                element(0xa0, [element(0xa1, laced), element(0x9b, [1])].concat()),
            ),
            document(1_000_000, entry.clone(), element(0xa3, [0, 1, 2])),
            document(
                1_000_000,
                entry.clone(),
                [cue.clone(), group(1, 0, &vec![b'a'; 1_048_577], 20)].concat(),
            ),
        ] {
            assert!(extract(&mut input, 1, Format::Srt).is_err());
        }
        let mut input = document(1_000_000, entry, cue);
        assert!(extract(&mut input, 2, Format::Srt).is_err());
        input.get_mut().pop();
        assert!(extract(&mut input, 1, Format::Srt).is_err());
    }
}
