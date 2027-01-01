// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sonarr API v3 series, episodes and shared media files.

use std::collections::{BTreeMap, HashMap, HashSet, btree_map::Entry};

use serde::{Deserialize, de::DeserializeOwned};

use crate::{Object, SnapshotError, paths, records};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SeriesId(i32);

impl SeriesId {
    pub fn get(self) -> i32 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EpisodeId(i32);

impl EpisodeId {
    pub fn get(self) -> i32 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EpisodeFileId(i32);

impl EpisodeFileId {
    pub fn get(self) -> i32 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Series {
    pub id: SeriesId,
    pub title: String,
    pub sort_title: Option<String>,
    pub genres: Vec<String>,
    /// Series year reported by Sonarr. Zero or omitted means unknown.
    pub year: Option<i32>,
    pub path: String,
    pub tvdb_id: Option<i32>,
    pub episodes: Vec<Episode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Episode {
    pub id: EpisodeId,
    /// The external episode ID is separate from the series and Sonarr IDs.
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub season_number: i32,
    pub episode_number: i32,
    pub file: Option<EpisodeFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeFile {
    pub id: EpisodeFileId,
    pub path: String,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct SeriesResource {
    id: i32,
    title: String,
    #[serde(default, deserialize_with = "crate::sort_title")]
    sort_title: Option<String>,
    #[serde(default, deserialize_with = "crate::genres")]
    genres: Vec<String>,
    #[serde(default)]
    year: i32,
    path: String,
    tvdb_id: Option<i32>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct EpisodeResource {
    id: i32,
    series_id: i32,
    tvdb_id: Option<i32>,
    title: String,
    season_number: i32,
    episode_number: i32,
    episode_file_id: Option<i32>,
    has_file: Option<bool>,
    episode_file: Option<Object<FileResource>>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct FileResource {
    id: i32,
    series_id: Option<i32>,
    season_number: Option<i32>,
    path: Option<String>,
    relative_path: Option<String>,
}

impl FileResource {
    fn check_owner(&self, episode: &EpisodeResource) -> Result<(), SnapshotError> {
        if self.series_id.is_some_and(|id| id != episode.series_id)
            || self
                .season_number
                .is_some_and(|n| n != episode.season_number)
        {
            return Err(SnapshotError::Conflict);
        }
        Ok(())
    }

    fn file_path(&self, directory: &str) -> Result<String, SnapshotError> {
        paths::file_path(
            directory,
            self.path.as_deref(),
            self.relative_path.as_deref(),
        )
    }
}

impl EpisodeResource {
    fn resolve_file(
        &self,
        directory: &str,
        files: &BTreeMap<i32, FileResource>,
    ) -> Result<Option<EpisodeFile>, SnapshotError> {
        // A missing relationship is safe only when explicitly fileless.
        let id = match (self.episode_file_id, self.has_file) {
            (Some(id), _) if id < 0 => return Err(SnapshotError::InvalidData),
            (None, Some(false)) | (Some(0), None | Some(false)) if self.episode_file.is_none() => {
                return Ok(None);
            }
            (None, _) => return Err(SnapshotError::Incomplete),
            (Some(0), _) | (_, Some(false)) => return Err(SnapshotError::Conflict),
            (Some(id), _) => id,
        };
        let file = files.get(&id).ok_or(SnapshotError::Incomplete)?;
        file.series_id.ok_or(SnapshotError::Incomplete)?;
        file.check_owner(self)?;
        let path = file.file_path(directory)?;
        // Optional includeEpisodeFile data may corroborate the files list,
        // but must never fill a hole in a partial response.
        if let Some(Object(inline)) = &self.episode_file {
            inline.check_owner(self)?;
            if inline.id != id
                || ((inline.path.is_some() || inline.relative_path.is_some())
                    && inline.file_path(directory)? != path)
            {
                return Err(SnapshotError::Conflict);
            }
        }
        Ok(Some(EpisodeFile {
            id: EpisodeFileId(id),
            path,
        }))
    }
}

fn title(value: String) -> Result<String, SnapshotError> {
    if value.trim().is_empty() || value.contains('\0') {
        return Err(SnapshotError::InvalidData);
    }
    Ok(value)
}

fn resources<T: DeserializeOwned + PartialEq>(
    bytes: &[u8],
    key: fn(&T) -> i32,
) -> Result<BTreeMap<i32, T>, SnapshotError> {
    let mut result = BTreeMap::new();
    for row in records::<T>(bytes)? {
        let id = key(&row);
        if id <= 0 {
            return Err(SnapshotError::InvalidData);
        }
        match result.entry(id) {
            Entry::Vacant(slot) => {
                slot.insert(row);
            }
            Entry::Occupied(slot) if slot.get() != &row => return Err(SnapshotError::Conflict),
            Entry::Occupied(_) => {}
        }
    }
    Ok(result)
}

/// Join one Sonarr instance's complete API v3 lists by ID. The same file
/// may belong to multiple episodes regardless of its name. Results are in
/// series ID order, with episodes in episode ID order.
///
/// GMS requires a title, a valid series directory and an explicit file
/// association or absence (`hasFile: false` or `episodeFileId: 0`).
/// A zero TVDB ID denotes no external ID.
///
/// Malformed arrays, conflicts and unresolved references reject the whole
/// snapshot. Callers must still ensure completeness. Missing records that
/// leave no dangling references cannot be detected from the lists alone.
pub fn snapshot(
    series: &[u8],
    episodes: &[u8],
    files: &[u8],
) -> Result<Vec<Series>, SnapshotError> {
    let mut shows = BTreeMap::new();
    for (id, row) in resources::<SeriesResource>(series, |s| s.id)? {
        paths::validate_directory(&row.path)?;
        if !(0..=9999).contains(&row.year) || row.tvdb_id.is_some_and(|n| n < 0) {
            return Err(SnapshotError::InvalidData);
        }
        shows.insert(
            id,
            Series {
                id: SeriesId(id),
                title: title(row.title)?,
                sort_title: row.sort_title,
                genres: row.genres,
                year: (row.year != 0).then_some(row.year),
                path: row.path,
                tvdb_id: row.tvdb_id.filter(|n| *n > 0),
                episodes: Vec::new(),
            },
        );
    }
    let files = resources::<FileResource>(files, |f| f.id)?;
    let mut owners = HashMap::new();
    let mut numbers = HashSet::new();
    for (id, ep) in resources::<EpisodeResource>(episodes, |ep| ep.id)? {
        if ep.series_id <= 0
            || ep.season_number < 0
            || ep.episode_number < 0
            || ep.tvdb_id.is_some_and(|id| id < 0)
        {
            return Err(SnapshotError::InvalidData);
        }
        let show = shows
            .get_mut(&ep.series_id)
            .ok_or(SnapshotError::Incomplete)?;
        if !numbers.insert((show.id, ep.season_number, ep.episode_number)) {
            return Err(SnapshotError::Conflict);
        }
        let file = ep.resolve_file(&show.path, &files)?;
        if let Some(source) = &file
            && owners
                .insert(source.path.clone(), source.id)
                .is_some_and(|id| id != source.id)
        {
            return Err(SnapshotError::Conflict);
        }
        show.episodes.push(Episode {
            id: EpisodeId(id),
            tvdb_id: ep.tvdb_id.filter(|n| *n > 0),
            title: title(ep.title)?,
            season_number: ep.season_number,
            episode_number: ep.episode_number,
            file,
        });
    }
    if owners.len() != files.len() {
        return Err(SnapshotError::Incomplete);
    }
    Ok(shows.into_values().collect())
}
