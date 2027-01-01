// SPDX-License-Identifier: AGPL-3.0-or-later

//! Evidence from Jellyfin-style media names. This module never opens files.

use crate::{SnapshotError, paths};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Zero-based directory component, counting from the media root.
    Folder(usize),
    /// The last component of the supplied path.
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value<'a> {
    Tmdb(i32),
    Tvdb(i32),
    /// Full title ID with its `tt` prefix and leading zeros.
    Imdb(&'a str),
    TitleYear {
        title: &'a str,
        year: u16,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hint<'a> {
    pub source: Source,
    pub value: Value<'a>,
}

/// Collect bracketed TMDB, TVDB and IMDb title IDs, plus the leading
/// `Title (YYYY)` in each component. GMS accepts years 1800 through 2099
/// to avoid interpreting common resolution labels as release dates.
/// TMDB and TVDB values must fit a positive i32. IMDb title IDs require
/// `tt` and at least seven digits. Results follow path order, retaining
/// duplicates and conflicting evidence.
///
/// # Errors
/// Returns [`SnapshotError::InvalidData`] for an unsafe relative Unix path.
pub fn from_path(path: &str) -> Result<Vec<Hint<'_>>, SnapshotError> {
    paths::relative_path(path)?;
    let mut hints = Vec::new();
    let mut parts = path.split('/').enumerate().peekable();
    while let Some((index, name)) = parts.next() {
        let source = if parts.peek().is_some() {
            Source::Folder(index)
        } else {
            Source::File
        };
        collect(name, source, &mut hints);
    }
    Ok(hints)
}

fn collect<'a>(name: &'a str, source: Source, hints: &mut Vec<Hint<'a>>) {
    let mut before_tags = true;
    for (offset, open) in name.match_indices(['[', '(', '{']) {
        // Stop at the next delimiter, even if an earlier tag was unfinished.
        let rest = &name[offset + 1..];
        let Some(end) = rest.find(['[', ']', '(', ')', '{', '}']) else {
            break;
        };
        if !matches!(
            (open, rest.as_bytes()[end]),
            ("[", b']') | ("(", b')') | ("{", b'}')
        ) {
            continue;
        }
        let tag = &rest[..end];
        let value = if let Some(id) = tag
            .split_once('-')
            .and_then(|(provider, id)| provider_id(provider, id))
        {
            id
        } else if before_tags
            && open == "("
            && tag.len() == 4
            && let Ok(year @ 1800..=2099) = tag.parse()
            && let title = name[..offset].trim()
            && !title.is_empty()
        {
            Value::TitleYear { title, year }
        } else {
            continue;
        };
        hints.push(Hint { source, value });
        before_tags = false;
    }
}

pub(crate) fn provider_id<'a>(provider: &str, id: &'a str) -> Option<Value<'a>> {
    if provider.eq_ignore_ascii_case("imdb") || provider.eq_ignore_ascii_case("imdbid") {
        let digits = id.strip_prefix("tt")?;
        return (digits.len() >= 7 && positive_decimal(digits)).then_some(Value::Imdb(id));
    }
    if !positive_decimal(id) {
        return None;
    }
    let number = id.parse().ok()?;
    if provider.eq_ignore_ascii_case("tmdb") || provider.eq_ignore_ascii_case("tmdbid") {
        Some(Value::Tmdb(number))
    } else if provider.eq_ignore_ascii_case("tvdb") || provider.eq_ignore_ascii_case("tvdbid") {
        Some(Value::Tvdb(number))
    } else {
        None
    }
}

fn positive_decimal(value: &str) -> bool {
    value.bytes().all(|n| n.is_ascii_digit()) && value.bytes().any(|n| n != b'0')
}
