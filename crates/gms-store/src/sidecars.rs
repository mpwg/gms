// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read local NFO evidence for an exact media path under a configured root.

use std::{
    io::{ErrorKind, Read},
    mem::discriminant,
    path::Path,
};

use gms_arr::{
    SnapshotError,
    nfo::{self, Document, Kind, MAX_BYTES},
    paths,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid NFO lookup path")]
    InvalidPath,
    #[error("NFO cannot be opened or read safely")]
    Unavailable,
    #[error("NFO exceeds the size limit")]
    TooLarge,
    #[error("invalid NFO document")]
    InvalidDocument,
    #[error("NFO belongs to a different media type")]
    WrongKind,
    #[error("conflicting NFO evidence")]
    Conflict,
}

/// Supply the scanned MP4 or MKV path for a movie or episode. For a series,
/// supply the relative path of its own `tvshow.nfo` below the media root.
/// Missing sidecars return `Ok(None)` if the media directory is accessible.
///
/// Movies can also use `movie.nfo` in the same folder below the media root.
/// Complementary fields are combined, with file-specific IDs first. As with
/// [`nfo::parse`], distinct IDs in a single document remain available for review.
///
/// # Errors
/// Reject unsafe paths, unreadable files, invalid or oversized documents,
/// mismatched document types and conflicting metadata across movie files.
pub fn read(root: &Path, relative: &Path, kind: Kind) -> Result<Option<Document>, Error> {
    paths::relative_path(relative.to_str().ok_or(Error::InvalidPath)?)
        .map_err(|_| Error::InvalidPath)?;
    let parent = relative.parent().ok_or(Error::InvalidPath)?;
    let in_folder = !parent.as_os_str().is_empty();
    if kind == Kind::TvShow {
        if !in_folder || !relative.ends_with("tvshow.nfo") {
            return Err(Error::InvalidPath);
        }
        return document(root, relative, kind);
    }

    let ext = relative.extension().ok_or(Error::InvalidPath)?;
    if !ext.eq_ignore_ascii_case("mp4") && !ext.eq_ignore_ascii_case("mkv") {
        return Err(Error::InvalidPath);
    }
    let path = relative.with_extension("nfo");
    let specific = document(root, &path, kind)?;
    if kind != Kind::Movie || !in_folder || path.ends_with("movie.nfo") {
        return Ok(specific);
    }
    let folder = document(root, &parent.join("movie.nfo"), kind)?;
    match (specific, folder) {
        (Some(file), Some(folder)) => merge(file, folder).map(Some),
        (file, folder) => Ok(file.or(folder)),
    }
}

fn document(root: &Path, path: &Path, kind: Kind) -> Result<Option<Document>, Error> {
    let file = match gms_files::open(root, path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            // ENOENT can also mean the media directory itself disappeared.
            let parent = path.parent().ok_or(Error::InvalidPath)?;
            gms_files::root_key(&root.join(parent)).map_err(|_| Error::Unavailable)?;
            return Ok(None);
        }
        Err(_) => return Err(Error::Unavailable),
    };
    // Read one byte beyond the limit to detect truncation even if the file grows.
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Unavailable)?;
    if bytes.len() > MAX_BYTES {
        return Err(Error::TooLarge);
    }
    let doc = nfo::parse(&bytes).map_err(|error| match error {
        SnapshotError::Conflict => Error::Conflict,
        _ => Error::InvalidDocument,
    })?;
    if doc.kind != kind {
        return Err(Error::WrongKind);
    }
    Ok(Some(doc))
}

pub(crate) fn merge(mut file: Document, mut folder: Document) -> Result<Document, Error> {
    file.title = agree(file.title, folder.title)?;
    file.year = agree(file.year, folder.year)?;
    for id in &folder.ids {
        if file
            .ids
            .iter()
            .any(|old| discriminant(old) == discriminant(id) && old != id)
        {
            return Err(Error::Conflict);
        }
    }
    folder.ids.retain(|id| !file.ids.contains(id));
    file.ids.extend(folder.ids);
    Ok(file)
}

fn agree<T: Eq>(file: Option<T>, folder: Option<T>) -> Result<Option<T>, Error> {
    match (file, folder) {
        (Some(a), Some(b)) if a != b => Err(Error::Conflict),
        (a, b) => Ok(a.or(b)),
    }
}
