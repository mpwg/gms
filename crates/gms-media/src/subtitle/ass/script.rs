// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{Cue, Style, Track};
use font8x8::{BASIC_FONTS, UnicodeFonts};
use std::collections::BTreeMap;
use std::io;

const STYLES: &str = "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding";
const EVENTS: &str =
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text";

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid ASS script")
}

fn unsupported(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, reason)
}

/// Parse a complete ASS v4+ script, resolving fonts, styles and geometry up front.
pub fn parse(text: &str) -> io::Result<Track> {
    if text.len() > 1 << 20 || text.contains('\0') {
        return Err(invalid());
    }
    let mut lines = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(';'));
    if lines.next() != Some("[Script Info]") {
        return Err(invalid());
    }
    let (width, height) = dimensions(lines.by_ref().take_while(|line| *line != "[V4+ Styles]"))?;

    if lines.next() != Some(STYLES) {
        return Err(invalid());
    }
    let mut styles = BTreeMap::new();
    for line in lines.by_ref().take_while(|line| *line != "[Events]") {
        let (name, value) = style(line.strip_prefix("Style: ").ok_or_else(invalid)?)?;
        if styles.len() == 64 || styles.insert(name, value).is_some() {
            return Err(invalid());
        }
    }
    if lines.next() != Some(EVENTS) {
        return Err(invalid());
    }
    let mut cues = Vec::new();
    for line in lines {
        if cues.len() == 4096 {
            return Err(unsupported("too many ASS lines"));
        }
        let fields = line.strip_prefix("Dialogue: ").ok_or_else(invalid)?;
        cues.push(dialogue(fields, &styles, width, height)?);
    }
    if cues.is_empty() {
        return Err(invalid());
    }
    cues.sort_by_key(|cue| cue.layer);
    Ok(Track {
        width,
        height,
        cues,
    })
}

fn dimensions<'a>(lines: impl Iterator<Item = &'a str>) -> io::Result<(usize, usize)> {
    let mut info = BTreeMap::new();
    for line in lines {
        let (key, value) = line.split_once(": ").ok_or_else(invalid)?;
        match (key, value) {
            ("ScriptType", "v4.00+")
            | ("YCbCr Matrix", "TV.709")
            | ("WrapStyle", "2")
            | ("ScaledBorderAndShadow", "yes")
            | ("Title" | "PlayResX" | "PlayResY" | "LayoutResX" | "LayoutResY", _) => {}
            _ => return Err(unsupported("unsupported ASS script setting")),
        }
        if info.insert(key, value).is_some() {
            return Err(invalid());
        }
    }
    if !info.contains_key("ScriptType") || !info.contains_key("YCbCr Matrix") {
        return Err(invalid());
    }
    let width = number(info.get("PlayResX").ok_or_else(invalid)?)?;
    let height = number(info.get("PlayResY").ok_or_else(invalid)?)?;
    if !(2..=3840).contains(&width)
        || !(2..=2160).contains(&height)
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
    {
        return Err(invalid());
    }
    match (info.get("LayoutResX"), info.get("LayoutResY")) {
        (None, None) => {}
        (Some(x), Some(y)) if number(x)? == width && number(y)? == height => {}
        _ => return Err(unsupported("ASS layout must match the script raster")),
    }
    Ok((width, height))
}

fn style(fields: &str) -> io::Result<(&str, Style)> {
    let columns: Vec<_> = fields.splitn(8, ',').collect();
    let &[
        name,
        font,
        size,
        primary,
        secondary,
        outline,
        back,
        settings,
    ] = columns.as_slice()
    else {
        return Err(invalid());
    };
    if name.is_empty() {
        return Err(invalid());
    }
    if font != "GMS Mono 8" {
        return Err(unsupported("unavailable ASS font"));
    }
    let size = number(size)?;
    if !(8..=64).contains(&size)
        || !size.is_multiple_of(8)
        || settings != "0,0,0,0,100,100,0,0,1,0,0,7,0,0,0,1"
    {
        return Err(unsupported("unsupported ASS style"));
    }
    for unused in [secondary, outline, back] {
        abgr(unused)?;
    }
    let [alpha, b, g, r] = abgr(primary)?;
    if alpha != 0 {
        return Err(unsupported("transparent ASS primary color"));
    }
    // Keep the four decimal digits of the BT.709 coefficients exact.
    // All three shifted code values are positive, including negative chroma.
    let [r, g, b] = [r, g, b].map(i32::from);
    let y = 2126 * r + 7152 * g + 722 * b;
    let round = |offset, numerator, scale| {
        let divisor = 255 * scale;
        ((offset * divisor + numerator + divisor / 2) / divisor) as u8
    };
    let color = [
        round(16, 219 * y, 10_000),
        round(128, 224 * (10_000 * b - y), 18_556),
        round(128, 224 * (10_000 * r - y), 15_748),
    ];
    Ok((
        name,
        Style {
            scale: size / 8,
            color,
        },
    ))
}

fn abgr(text: &str) -> io::Result<[u8; 4]> {
    let hex = text.strip_prefix("&H").ok_or_else(invalid)?;
    if hex.len() != 8 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    Ok(u32::from_str_radix(hex, 16)
        .map_err(|_| invalid())?
        .to_be_bytes())
}

fn dialogue(
    fields: &str,
    styles: &BTreeMap<&str, Style>,
    width: usize,
    height: usize,
) -> io::Result<Cue> {
    let columns: Vec<_> = fields.splitn(10, ',').collect();
    let &[
        layer,
        start,
        end,
        name,
        _,
        left,
        right,
        vertical,
        effect,
        body,
    ] = columns.as_slice()
    else {
        return Err(invalid());
    };
    if !effect.is_empty()
        || [left, right, vertical]
            .iter()
            .any(|m| number(m).ok() != Some(0))
    {
        return Err(unsupported("unsupported ASS dialogue effect or margins"));
    }
    let layer = number(layer)?;
    let time = ticks(start)?..ticks(end)?;
    let style = *styles.get(name).ok_or_else(invalid)?;
    let (position, text) = body
        .strip_prefix(r"{\pos(")
        .and_then(|b| b.split_once(")}"))
        .ok_or_else(|| unsupported("expected one ASS position"))?;
    let (x, y) = position.split_once(',').ok_or_else(invalid)?;
    let (x, y) = (number(x)?, number(y)?);
    if text.contains(['{', '}', '\\']) || !text.bytes().all(|b| (32..=126).contains(&b)) {
        return Err(unsupported("unsupported ASS override or glyph"));
    }
    let size = 8 * style.scale;
    if time.is_empty()
        || text.trim().is_empty()
        || text.len() > 256
        || x > width
        || text.len() * size > width - x
        || y > height
        || size > height - y
    {
        return Err(invalid());
    }
    let glyphs = text
        .chars()
        .map(|c| {
            BASIC_FONTS
                .get(c)
                .ok_or_else(|| unsupported("missing ASS glyph"))
        })
        .collect::<io::Result<_>>()?;
    Ok(Cue {
        time,
        layer,
        x,
        y,
        style,
        glyphs,
    })
}

fn number(text: &str) -> io::Result<usize> {
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    text.parse().map_err(|_| invalid())
}

fn ticks(text: &str) -> io::Result<i64> {
    let (hours, rest) = text.split_once(':').ok_or_else(invalid)?;
    let (minutes, rest) = rest.split_once(':').ok_or_else(invalid)?;
    let (seconds, hundredths) = rest.split_once('.').ok_or_else(invalid)?;
    if hours.len() > 3 || minutes.len() != 2 || seconds.len() != 2 || hundredths.len() != 2 {
        return Err(invalid());
    }
    let (h, m, s) = (number(hours)?, number(minutes)?, number(seconds)?);
    if h > 595 || m > 59 || s > 59 {
        return Err(invalid());
    }
    let centis = ((h * 60 + m) * 60 + s) * 100 + number(hundredths)?;
    Ok(centis as i64 * 100_000)
}
