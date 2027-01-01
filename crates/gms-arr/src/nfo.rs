// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read identity evidence from a single in-memory UTF-8 NFO document.

use quick_xml::{
    Reader, XmlVersion,
    escape::resolve_xml_entity,
    events::{BytesStart, Event, attributes::Attributes},
};

use crate::{
    SnapshotError::{self, InvalidData},
    hints::{self, Value},
};

/// Maximum size of one input document, including its optional UTF-8 BOM.
pub const MAX_BYTES: usize = 1 << 20;
const MAX_EVENTS: usize = 32_768;
const MAX_DEPTH: usize = 32;
const MAX_ATTRIBUTES: usize = 32;
const MAX_FIELD_BYTES: usize = 4096;
const MAX_IDS: usize = 64;
const XML_SPACE: [char; 4] = [' ', '\t', '\r', '\n'];

/// Scope for all IDs and title information in a single document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Movie,
    TvShow,
    Episode,
}

/// A provider ID explicitly marked by the tag name or a uniqueid type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Id {
    Tmdb(i32),
    Tvdb(i32),
    Imdb(String),
}

impl Id {
    pub fn as_value(&self) -> Value<'_> {
        match self {
            Self::Tmdb(id) => Value::Tmdb(*id),
            Self::Tvdb(id) => Value::Tvdb(*id),
            Self::Imdb(id) => Value::Imdb(id),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub kind: Kind,
    pub title: Option<String>,
    /// Release year for movies and shows, air year for episodes.
    pub year: Option<u16>,
    pub ids: Vec<Id>,
}

impl Document {
    /// All provider IDs in source order, followed by a complete title/year pair.
    pub fn values(&self) -> impl Iterator<Item = Value<'_>> {
        let pair = self
            .title
            .as_deref()
            .zip(self.year)
            .map(|(title, year)| Value::TitleYear { title, year });
        self.ids.iter().map(Id::as_value).chain(pair)
    }

    fn new(name: &str) -> Result<Self, SnapshotError> {
        let kind = match name {
            "movie" => Kind::Movie,
            "tvshow" => Kind::TvShow,
            "episodedetails" => Kind::Episode,
            _ => return Err(InvalidData),
        };
        Ok(Self {
            kind,
            title: None,
            year: None,
            ids: Vec::new(),
        })
    }

    fn record(&mut self, field: Field, text: &str) -> Result<(), SnapshotError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(InvalidData);
        }
        match field {
            Field::Title => agree(&mut self.title, text.to_owned())?,
            Field::Year => agree(&mut self.year, year(text)?)?,
            Field::Date => agree(&mut self.year, date_year(text)?)?,
            Field::Id(provider) => {
                if self.ids.len() >= MAX_IDS {
                    return Err(InvalidData);
                }
                let id = match hints::provider_id(provider, text) {
                    Some(Value::Tvdb(id)) => Id::Tvdb(id),
                    Some(Value::Tmdb(id)) => Id::Tmdb(id),
                    Some(Value::Imdb(id)) => Id::Imdb(id.to_owned()),
                    _ => return Err(InvalidData),
                };
                self.ids.push(id);
            }
        }
        Ok(())
    }
}

fn agree<T: Eq>(slot: &mut Option<T>, value: T) -> Result<(), SnapshotError> {
    if slot.as_ref().is_some_and(|existing| existing != &value) {
        return Err(SnapshotError::Conflict);
    }
    *slot = Some(value);
    Ok(())
}

fn year(text: &str) -> Result<u16, SnapshotError> {
    match text.parse() {
        Ok(year @ 1800..=2099) if text.len() == 4 => Ok(year),
        _ => Err(InvalidData),
    }
}

// Kodi uses YYYY-MM-DD. A valid year prefix cannot rescue a malformed date.
fn date_year(text: &str) -> Result<u16, SnapshotError> {
    let (yyyy, rest) = text.split_once('-').ok_or(InvalidData)?;
    let (mm, dd) = rest.split_once('-').ok_or(InvalidData)?;
    let year = year(yyyy)?;
    if mm.len() != 2 || dd.len() != 2 || !mm.bytes().chain(dd.bytes()).all(|b| b.is_ascii_digit()) {
        return Err(InvalidData);
    }
    let days = match mm {
        "02" if year.is_multiple_of(400) || year.is_multiple_of(4) && !year.is_multiple_of(100) => {
            29
        }
        "02" => 28,
        "04" | "06" | "09" | "11" => 30,
        "01" | "03" | "05" | "07" | "08" | "10" | "12" => 31,
        _ => return Err(InvalidData),
    };
    let day = dd.parse::<u8>().map_err(|_| InvalidData)?;
    (1..=days).contains(&day).then_some(year).ok_or(InvalidData)
}

enum Field {
    Title,
    Year,
    Date,
    Id(&'static str),
}

fn field(kind: Kind, name: &str, provider: Option<&str>) -> Option<Field> {
    match name {
        "title" | "name" | "localtitle" => Some(Field::Title),
        // Kodi's episode year and premiere belong to the parent series.
        "year" if kind != Kind::Episode => Some(Field::Year),
        "premiered" | "releasedate" if kind != Kind::Episode => Some(Field::Date),
        "aired" if kind == Kind::Episode => Some(Field::Date),
        "tmdbid" => Some(Field::Id("tmdb")),
        "tvdbid" => Some(Field::Id("tvdb")),
        "imdbid" => Some(Field::Id("imdb")),
        "uniqueid" => ["tmdb", "tvdb", "imdb"]
            .into_iter()
            .find(|id| provider.is_some_and(|p| p.eq_ignore_ascii_case(id)))
            .map(Field::Id),
        _ => None,
    }
}

fn attributes(element: &BytesStart<'_>) -> Result<Option<String>, SnapshotError> {
    if !valid_name(element.name().0) {
        return Err(InvalidData);
    }
    check_spacing(element.attributes_raw())?;
    let mut provider = None;
    for (index, attribute) in element.attributes().enumerate() {
        let attribute = attribute.map_err(|_| InvalidData)?;
        if index >= MAX_ATTRIBUTES || !valid_name(attribute.key.0) || attribute.value.contains('<')
        {
            return Err(InvalidData);
        }
        let value = attribute
            .normalized_value(XmlVersion::Explicit1_0)
            .map_err(|_| InvalidData)?;
        if !value.chars().all(xml_char) || (attribute.key.0 == "xmlns" && !value.is_empty()) {
            return Err(InvalidData);
        }
        if attribute.key.0 == "type" {
            provider = Some(value.into_owned());
        }
    }
    Ok(provider)
}

// Restrict markup names to the ASCII subset used in these NFOs. Field
// values, including titles, can use the full XML 1.0 character repertoire.
fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'_'))
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b':'))
}

fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\r' | '\n' | ' '..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
}

// quick-xml accepts adjacent quoted attributes without the XML separator.
// XML 1.0, productions 40 and 44, require whitespace between attributes.
fn check_spacing(mut input: &str) -> Result<(), SnapshotError> {
    while let Some(open) = input.find(['\'', '"']) {
        let quote = char::from(input.as_bytes()[open]);
        let (_, remaining) = input[open + 1..].split_once(quote).ok_or(InvalidData)?;
        if !remaining.is_empty() && !remaining.starts_with(XML_SPACE) {
            return Err(InvalidData);
        }
        input = remaining;
    }
    Ok(())
}

fn declaration(text: &str) -> Result<(), SnapshotError> {
    check_spacing(text)?;
    let mut attrs = Attributes::new(text, "xml".len());
    let first = attrs.next().ok_or(InvalidData)?.map_err(|_| InvalidData)?;
    if first.key.0 != "version" || first.value != "1.0" {
        return Err(InvalidData);
    }
    for (index, attr) in attrs.enumerate() {
        let attr = attr.map_err(|_| InvalidData)?;
        match attr.key.0 {
            "encoding" if index == 0 && attr.value.eq_ignore_ascii_case("UTF-8") => {}
            "standalone" if matches!(attr.value.as_ref(), "yes" | "no") => {}
            _ => return Err(InvalidData),
        }
    }
    Ok(())
}

/// Read only direct children of one movie, TV show or episode. XML 1.0
/// markup names are limited to ASCII. UTF-8 titles retain their text.
///
/// The parser allows [`MAX_BYTES`] input bytes, 32 levels, 32 attributes per
/// element, 32,768 XML events, 4096 bytes per selected field and 64 IDs.
///
/// # Errors
/// Reject invalid or oversized XML, DTDs, custom entities, unrecognized
/// roots and malformed known fields. Conflicting titles or years require
/// review. Different provider IDs are preserved, including duplicates.
pub fn parse(bytes: &[u8]) -> Result<Document, SnapshotError> {
    if bytes.len() > MAX_BYTES {
        return Err(InvalidData);
    }
    let input = str::from_utf8(bytes).map_err(|_| InvalidData)?;
    if !input.chars().all(xml_char) {
        return Err(InvalidData);
    }
    let mut reader = Reader::from_str(input);
    reader.config_mut().enable_all_checks(true);
    reader.config_mut().expand_empty_elements = true;
    let mut document: Option<Document> = None;
    let mut depth = 0usize;
    let mut selected = None;
    let mut text = String::new();
    for event_index in 0..MAX_EVENTS {
        match reader.read_event().map_err(|_| InvalidData)? {
            Event::Start(start) => {
                if depth >= MAX_DEPTH {
                    return Err(InvalidData);
                }
                let provider = attributes(&start)?;
                let name = start.name().0;
                match depth {
                    0 if document.is_none() => document = Some(Document::new(name)?),
                    0 => return Err(InvalidData),
                    1 => {
                        let kind = document.as_ref().ok_or(InvalidData)?.kind;
                        selected = field(kind, name, provider.as_deref());
                        text.clear();
                    }
                    _ if selected.is_some() => return Err(InvalidData),
                    _ => {}
                }
                depth += 1;
            }
            Event::End(_) => {
                depth = depth.checked_sub(1).ok_or(InvalidData)?;
                if depth == 1
                    && let Some(field) = selected.take()
                {
                    document.as_mut().ok_or(InvalidData)?.record(field, &text)?;
                }
            }
            Event::Text(data) => {
                if data.contains("]]>") || (depth <= 1 && !data.trim_matches(XML_SPACE).is_empty())
                {
                    return Err(InvalidData);
                }
                if selected.is_some() {
                    text.push_str(&data.xml10_content());
                }
            }
            Event::CData(data) if depth >= 2 => {
                if selected.is_some() {
                    text.push_str(&data.xml10_content());
                }
            }
            Event::GeneralRef(reference) if depth >= 2 => {
                if let Some(ch) = reference.resolve_char_ref().map_err(|_| InvalidData)? {
                    if !xml_char(ch) {
                        return Err(InvalidData);
                    }
                    if selected.is_some() {
                        text.push(ch);
                    }
                } else {
                    let decoded = resolve_xml_entity(&reference).ok_or(InvalidData)?;
                    if selected.is_some() {
                        text.push_str(decoded);
                    }
                }
            }
            Event::Comment(_) => {}
            Event::Decl(decl) if event_index == 0 => declaration(&decl)?,
            Event::Eof if depth == 0 => return document.ok_or(InvalidData),
            _ => return Err(InvalidData),
        }
        if text.len() > MAX_FIELD_BYTES {
            return Err(InvalidData);
        }
    }
    Err(InvalidData)
}
