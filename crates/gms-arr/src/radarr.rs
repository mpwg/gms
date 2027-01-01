// SPDX-License-Identifier: AGPL-3.0-or-later

//! One Radarr instance's movie catalog and associated files.

use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;

use crate::{Object, SnapshotError, paths, records};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MovieId(i32);

impl MovieId {
    pub fn get(self) -> i32 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MovieFileId(i32);

impl MovieFileId {
    pub fn get(self) -> i32 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Movie {
    pub id: MovieId,
    pub title: String,
    pub sort_title: Option<String>,
    pub genres: Vec<String>,
    /// Release year reported by Radarr. Zero or omitted means unknown.
    pub year: Option<i32>,
    pub path: String,
    pub tmdb_id: Option<i32>,
    pub file: Option<MovieFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieFile {
    pub id: MovieFileId,
    pub path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MovieResource {
    id: i32,
    title: String,
    #[serde(default, deserialize_with = "crate::sort_title")]
    sort_title: Option<String>,
    #[serde(default, deserialize_with = "crate::genres")]
    genres: Vec<String>,
    #[serde(default)]
    year: i32,
    path: String,
    tmdb_id: Option<i32>,
    movie_file_id: Option<i32>,
    has_file: Option<bool>,
    movie_file: Option<Object<FileResource>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileResource {
    id: i32,
    movie_id: Option<i32>,
    path: Option<String>,
    relative_path: Option<String>,
}

#[derive(PartialEq)]
struct Pending {
    movie: Movie,
    file_id: Option<MovieFileId>,
    file_absent: bool,
}

impl Pending {
    fn new(row: MovieResource) -> Result<Self, SnapshotError> {
        if row.id <= 0
            || row.title.trim().is_empty()
            || row.title.contains('\0')
            || !(0..=9999).contains(&row.year)
            || row.tmdb_id.is_some_and(|id| id < 0)
            || row.movie_file_id.is_some_and(|id| id < 0)
        {
            return Err(SnapshotError::InvalidData);
        }
        paths::validate_directory(&row.path)?;
        if matches!(
            (row.has_file, row.movie_file_id),
            (Some(true), Some(0)) | (Some(false), Some(1..))
        ) {
            return Err(SnapshotError::Conflict);
        }
        let mut pending = Self {
            movie: Movie {
                id: MovieId(row.id),
                title: row.title,
                sort_title: row.sort_title,
                genres: row.genres,
                year: (row.year != 0).then_some(row.year),
                path: row.path,
                tmdb_id: row.tmdb_id.filter(|id| *id > 0),
                file: None,
            },
            file_id: row.movie_file_id.filter(|id| *id > 0).map(MovieFileId),
            file_absent: row.has_file == Some(false) || row.movie_file_id == Some(0),
        };
        if let Some(Object(file)) = row.movie_file {
            pending.attach(file)?;
        }
        Ok(pending)
    }

    fn attach(&mut self, row: FileResource) -> Result<(), SnapshotError> {
        if row.id <= 0 {
            return Err(SnapshotError::InvalidData);
        }
        let id = MovieFileId(row.id);
        if self.file_absent
            || self.file_id.is_some_and(|expected| expected != id)
            || row
                .movie_id
                .is_some_and(|owner| owner != self.movie.id.get())
        {
            return Err(SnapshotError::Conflict);
        }
        let path = paths::file_path(
            &self.movie.path,
            row.path.as_deref(),
            row.relative_path.as_deref(),
        )?;
        let file = MovieFile { id, path };
        if self.movie.file.as_ref().is_some_and(|old| old != &file) {
            return Err(SnapshotError::Conflict);
        }
        self.movie.file = Some(file);
        Ok(())
    }
}

/// Join a single instance's movie and moviefile lists. Only an explicit
/// absence can remove a file, even if neither list contains its metadata.
pub fn snapshot(movies: &[u8], files: &[u8]) -> Result<Vec<Movie>, SnapshotError> {
    let mut pending = BTreeMap::new();
    for row in records::<MovieResource>(movies)? {
        let item = Pending::new(row)?;
        if pending.get(&item.movie.id).is_some_and(|old| old != &item) {
            return Err(SnapshotError::Conflict);
        }
        pending.insert(item.movie.id, item);
    }
    for file in records::<FileResource>(files)? {
        let owner = file.movie_id.ok_or(SnapshotError::Incomplete)?;
        if owner <= 0 {
            return Err(SnapshotError::InvalidData);
        }
        pending
            .get_mut(&MovieId(owner))
            .ok_or(SnapshotError::Incomplete)?
            .attach(file)?;
    }

    let mut ids = HashSet::new();
    let mut paths = HashSet::new();
    for item in pending.values() {
        if let Some(file) = &item.movie.file {
            if !ids.insert(file.id) || !paths.insert(&file.path) {
                return Err(SnapshotError::Conflict);
            }
        } else if !item.file_absent {
            return Err(SnapshotError::Incomplete);
        }
    }
    Ok(pending.into_values().map(|item| item.movie).collect())
}
