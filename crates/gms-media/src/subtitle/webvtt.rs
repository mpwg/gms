// SPDX-License-Identifier: AGPL-3.0-or-later

//! Render an inclusive subtitle window as WebVTT.

use super::Format;
use std::io::{self, ErrorKind};

const TEXT_LIMIT: usize = 8 * 1024 * 1024;
const TICKS_PER_MS: u64 = 10_000;

/// Times on the source timeline, in 100 ns ticks.
#[derive(Default, Debug, Copy, Clone)]
pub struct Window {
    pub start_ticks: u64,
    pub end_ticks: Option<u64>,
    pub copy_timestamps: bool,
    pub add_time_map: bool,
}

impl Window {
    fn includes(self, start: u64, end: u64) -> bool {
        end >= self.start_ticks && self.end_ticks.is_none_or(|limit| start <= limit)
    }

    fn timestamp(self, ticks: u64) -> String {
        let origin = if self.copy_timestamps {
            0
        } else {
            self.start_ticks
        };
        let ms = ticks.saturating_sub(origin) / TICKS_PER_MS;
        let seconds = ms / 1_000;
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60,
            ms % 1_000
        )
    }
}

fn invalid() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "invalid subtitle data")
}

fn ticks(raw: &str, format: Format) -> Option<u64> {
    let (separator, hour_digits, fraction_digits, unit_ms) = match format {
        Format::Srt => (',', 2, 3, 1),
        Format::WebVtt => ('.', 2, 3, 1),
        Format::Ass => ('.', 1, 2, 10),
        Format::Pgs => return None,
    };
    let (clock, fraction) = raw.rsplit_once(separator)?;
    let (prefix, seconds) = clock.rsplit_once(':')?;
    let (hours, minutes) = match prefix.split_once(':') {
        Some(pair) => pair,
        None if format == Format::WebVtt => ("00", prefix),
        None => return None,
    };
    if hours.len() < hour_digits
        || minutes.len() != 2
        || seconds.len() != 2
        || fraction.len() != fraction_digits
        || ![hours, minutes, seconds, fraction]
            .iter()
            .all(|field| field.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let minutes = minutes.parse::<u64>().ok().filter(|&n| n < 60)?;
    let seconds = seconds.parse::<u64>().ok().filter(|&n| n < 60)?;
    let ms = fraction.parse::<u64>().ok()? * unit_ms;
    hours
        .parse::<u64>()
        .ok()?
        .checked_mul(3_600_000)?
        .checked_add((minutes * 60 + seconds) * 1_000 + ms)?
        .checked_mul(TICKS_PER_MS)
}

struct Writer {
    window: Window,
    output: String,
}

impl Writer {
    fn push(&mut self, text: &str) -> io::Result<()> {
        if text.len() > TEXT_LIMIT - self.output.len() {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "WebVTT output exceeds 8 MiB",
            ));
        }
        self.output.push_str(text);
        Ok(())
    }

    fn caption(&mut self, format: Format, block: &str) -> io::Result<()> {
        let webvtt = format == Format::WebVtt;
        if webvtt && block.split_ascii_whitespace().next() == Some("NOTE") {
            return Ok(());
        }
        let (first, rest) = block.split_once('\n').ok_or_else(invalid)?;
        if webvtt && matches!(first.trim_end(), "STYLE" | "REGION") && !block.contains("-->") {
            self.push("\n\n")?;
            return self.push(block);
        }
        let (id, timing, text) = if first.contains("-->") {
            (None, first, rest)
        } else {
            if !webvtt && first.trim().parse::<u64>().is_err() {
                return Err(invalid());
            }
            let (timing, text) = rest.split_once('\n').ok_or_else(invalid)?;
            (webvtt.then_some(first), timing, text)
        };
        let (start, end) = timing.split_once("-->").ok_or_else(invalid)?;
        let start = ticks(start.trim(), format).ok_or_else(invalid)?;
        let end = end.trim();
        let (end, settings) = end.split_at(end.find([' ', '\t']).unwrap_or(end.len()));
        let end = ticks(end, format).ok_or_else(invalid)?;
        if end < start
            || text.trim().is_empty()
            || text.contains("-->")
            || settings.contains("-->")
            || (!webvtt && !settings.is_empty())
        {
            return Err(invalid());
        }
        if self.window.includes(start, end) {
            self.timing(id, start, end, settings)?;
            if webvtt {
                self.webvtt_text(start, end, text)?;
            } else {
                self.push(text)?;
            }
        }
        Ok(())
    }

    fn timing(&mut self, id: Option<&str>, start: u64, end: u64, settings: &str) -> io::Result<()> {
        self.push("\n\n")?;
        if let Some(id) = id {
            self.push(id)?;
            self.push("\n")?;
        }
        self.push(&self.window.timestamp(start))?;
        self.push(" --> ")?;
        self.push(&self.window.timestamp(end))?;
        self.push(settings)?;
        self.push("\n")
    }

    // WebVTT inline timestamps share the timeline of the enclosing cue.
    fn webvtt_text(&mut self, mut previous: u64, end: u64, text: &str) -> io::Result<()> {
        let begin = self.output.len();
        let mut parts = text.split('<');
        self.push(parts.next().unwrap_or_default())?;
        for part in parts {
            if part.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                let (time, rest) = part.split_once('>').ok_or_else(invalid)?;
                let time = ticks(time, Format::WebVtt)
                    .filter(|&time| previous < time && time < end)
                    .ok_or_else(invalid)?;
                if self.window.copy_timestamps || time > self.window.start_ticks {
                    self.push(&format!("<{}>", self.window.timestamp(time)))?;
                }
                previous = time;
                // Removing a timestamp-only line must not split the cue.
                if self.output.ends_with('\n') {
                    self.push(rest.trim_start_matches('\n'))?;
                } else {
                    self.push(rest)?;
                }
            } else {
                self.push("<")?;
                self.push(part)?;
            }
        }
        self.finish_text(begin)
    }

    fn ass(&mut self, text: &str) -> io::Result<()> {
        const FIELDS: &str =
            "Format:Layer,Start,End,Style,Name,MarginL,MarginR,MarginV,Effect,Text";
        let mut lines = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with(';'));
        if lines.next() != Some("[Script Info]")
            || !lines.any(|line| line == "[Events]")
            || !lines
                .next()
                .is_some_and(|line| line.replace(' ', "").eq_ignore_ascii_case(FIELDS))
        {
            return Err(invalid());
        }
        for line in lines.take_while(|line| !line.starts_with('[')) {
            if line.starts_with("Comment:") {
                continue;
            }
            let dialogue = line.strip_prefix("Dialogue:").ok_or_else(invalid)?;
            // Text may itself contain commas. Only the first nine delimit fields.
            let mut fields = dialogue.splitn(10, ',');
            let start = ticks(fields.nth(1).ok_or_else(invalid)?.trim(), Format::Ass)
                .ok_or_else(invalid)?;
            let end = ticks(fields.next().ok_or_else(invalid)?.trim(), Format::Ass)
                .ok_or_else(invalid)?;
            let text = fields.nth(6).ok_or_else(invalid)?;
            if end < start || text.trim().is_empty() {
                return Err(invalid());
            }
            if self.window.includes(start, end) {
                self.timing(None, start, end, "")?;
                self.ass_text(text)?;
            }
        }
        Ok(())
    }

    fn ass_text(&mut self, text: &str) -> io::Result<()> {
        let begin = self.output.len();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            match c {
                '{' => {
                    let (commands, rest) = chars.as_str().split_once('}').ok_or_else(invalid)?;
                    if commands.split('\\').any(|cmd| {
                        cmd.strip_prefix('p').is_some_and(|arg| {
                            arg.trim_start().starts_with(|c: char| c.is_ascii_digit())
                        })
                    }) {
                        return Err(io::Error::new(ErrorKind::Unsupported, "ASS vector drawing"));
                    }
                    chars = rest.chars();
                }
                '\\' if chars.as_str().starts_with(['N', 'n']) => {
                    chars.next();
                    if !self.output.ends_with('\n') {
                        self.push("\n")?;
                    }
                }
                '\\' if chars.as_str().starts_with('h') => {
                    chars.next();
                    self.push("\u{a0}")?;
                }
                '&' => self.push("&amp;")?,
                '<' => self.push("&lt;")?,
                '>' => self.push("&gt;")?,
                c => self.push(c.encode_utf8(&mut [0; 4]))?,
            }
        }
        self.finish_text(begin)
    }

    fn finish_text(&mut self, begin: usize) -> io::Result<()> {
        if self.output.len() > begin && self.output.ends_with('\n') {
            self.output.pop();
        }
        if self.output.len() == begin {
            return Err(invalid());
        }
        Ok(())
    }
}

/// Select SRT, WebVTT or plain ASS v4+ dialogue intersecting the window.
/// Keep the entire cue end even beyond the inclusive upper bound.
/// Both UTF-8 input and WebVTT output must fit the 8 MiB text track budget.
pub fn render(format: Format, input: &[u8], window: Window) -> io::Result<Vec<u8>> {
    if format == Format::Pgs {
        return Err(io::Error::new(
            ErrorKind::Unsupported,
            "expected text subtitles",
        ));
    }
    if input.len() > TEXT_LIMIT {
        return Err(invalid());
    }
    let mut text = str::from_utf8(input).map_err(|_| invalid())?;
    let normalized;
    if text.contains('\r') {
        normalized = text.replace("\r\n", "\n");
        text = &normalized;
    }
    let text = text.trim_start_matches('\u{feff}');
    if text.trim().is_empty() || text.contains(['\0', '\r']) {
        return Err(invalid());
    }
    let mut writer = Writer {
        window,
        output: String::from("WEBVTT"),
    };
    if window.add_time_map {
        writer.push("\nX-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000")?;
    }
    if format == Format::Ass {
        writer.ass(text)?;
        return Ok(writer.output.into_bytes());
    }
    let mut blocks = text
        .split("\n\n")
        .map(|s| s.trim_matches('\n'))
        .filter(|s| !s.is_empty());
    if format == Format::WebVtt {
        let header = blocks.next().ok_or_else(invalid)?;
        if header.split_ascii_whitespace().next() != Some("WEBVTT") || header.contains("-->") {
            return Err(invalid());
        }
    }
    for block in blocks {
        writer.caption(format, block)?;
    }
    Ok(writer.output.into_bytes())
}

#[cfg(test)]
mod tests;
