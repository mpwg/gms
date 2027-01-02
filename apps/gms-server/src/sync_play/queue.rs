// SPDX-License-Identifier: AGPL-3.0-or-later

//! A movie can appear repeatedly. Keep its occurrence ID stable across edits
//! and resolve the current index in the order sent to SyncPlay clients.

use super::input::{Action, MAX_QUEUE, Repeat, Shuffle};
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
struct Entry {
    item: Uuid,
    id: Uuid,
}

impl Entry {
    fn new(item: Uuid) -> Self {
        Self {
            item,
            id: Uuid::new_v4(),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Queue {
    entries: Vec<Entry>,
    current: Option<Uuid>,
    repeat: Repeat,
    // Preserve the unshuffled order, including additions and removals.
    sorted: Option<Vec<Entry>>,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            current: None,
            repeat: Repeat::RepeatNone,
            sorted: None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Effect {
    Changed(&'static str),
    Selected(&'static str, i64),
    Stopped,
    Ignored,
}

impl Queue {
    pub(super) fn apply(&mut self, action: &Action) -> Result<Effect, StatusCode> {
        Ok(match action {
            Action::SetNewQueue {
                items,
                index,
                ticks,
            } => {
                if *index >= items.len() || items.len() > MAX_QUEUE || *ticks < 0 {
                    return Err(StatusCode::BAD_REQUEST);
                }
                self.entries = items.iter().copied().map(Entry::new).collect();
                self.current = Some(self.entries[*index].id);
                self.sorted = None;
                Effect::Selected("NewPlaylist", *ticks)
            }
            Action::Queue { items, next } => {
                if items.is_empty() || items.len() > MAX_QUEUE - self.entries.len() {
                    return Err(StatusCode::BAD_REQUEST);
                }
                let additions: Vec<_> = items.iter().copied().map(Entry::new).collect();
                for order in std::iter::once(&mut self.entries).chain(&mut self.sorted) {
                    let index = if *next {
                        order
                            .iter()
                            .position(|e| Some(e.id) == self.current)
                            .map_or(0, |i| i + 1)
                    } else {
                        order.len()
                    };
                    order.splice(index..index, additions.iter().copied());
                }
                Effect::Changed(if *next { "QueueNext" } else { "Queue" })
            }
            Action::MovePlaylistItem { id, index } => {
                let from = self.index(*id).ok_or(StatusCode::BAD_REQUEST)?;
                if *index >= self.entries.len() {
                    return Err(StatusCode::BAD_REQUEST);
                }
                let entry = self.entries.remove(from);
                self.entries.insert(*index, entry);
                Effect::Changed("MoveItem")
            }
            Action::RemoveFromPlaylist {
                ids,
                clear,
                clear_playing,
            } => self.remove(ids, *clear, *clear_playing)?,
            Action::SetPlaylistItem(id) => {
                if self.index(*id).is_none() {
                    return Err(StatusCode::BAD_REQUEST);
                }
                self.current = Some(*id);
                Effect::Selected("SetCurrentItem", 0)
            }
            Action::NextItem(id) => self.navigate(*id, true),
            Action::PreviousItem(id) => self.navigate(*id, false),
            Action::SetRepeatMode(mode) => {
                self.repeat = *mode;
                Effect::Changed("RepeatMode")
            }
            Action::SetShuffleMode(mode) => {
                match mode {
                    Shuffle::Shuffle if self.sorted.is_none() => {
                        self.sorted = Some(self.entries.clone());
                        self.entries.sort_by_cached_key(|_| Uuid::new_v4());
                    }
                    Shuffle::Sorted => {
                        if let Some(sorted) = self.sorted.take() {
                            self.entries = sorted;
                        }
                    }
                    _ => {}
                }
                Effect::Changed("ShuffleMode")
            }
            _ => Effect::Ignored,
        })
    }

    fn remove(
        &mut self,
        ids: &[Uuid],
        clear: bool,
        clear_playing: bool,
    ) -> Result<Effect, StatusCode> {
        if ids.len() > MAX_QUEUE || ids.iter().any(|id| self.index(*id).is_none()) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let keep = |entry: &Entry| {
            if clear {
                !clear_playing && Some(entry.id) == self.current
            } else {
                !ids.contains(&entry.id)
            }
        };
        let playing = self.current.and_then(|id| self.index(id));
        let next =
            playing.and_then(|index| self.entries[index..].iter().find(|e| keep(e)).copied());
        self.entries.retain(keep);
        if let Some(sorted) = &mut self.sorted {
            sorted.retain(keep);
        }
        if self.entries.is_empty() {
            self.current = None;
            return Ok(Effect::Stopped);
        }
        if playing.is_some() && self.current != next.map(|e| e.id) {
            self.current = next.or_else(|| self.entries.last().copied()).map(|e| e.id);
            return Ok(Effect::Selected("RemoveItems", 0));
        }
        Ok(Effect::Changed("RemoveItems"))
    }

    fn navigate(&mut self, id: Uuid, forward: bool) -> Effect {
        let Some(index) = self
            .current
            .filter(|current| *current == id)
            .and_then(|id| self.index(id))
        else {
            return Effect::Ignored;
        };
        let len = self.entries.len();
        let target = match (self.repeat, forward) {
            (Repeat::RepeatOne, _) => index,
            (Repeat::RepeatAll, true) => (index + 1) % len,
            (Repeat::RepeatAll, false) => (index + len - 1) % len,
            (Repeat::RepeatNone, true) => index + 1,
            (Repeat::RepeatNone, false) => index.checked_sub(1).unwrap_or(len),
        };
        self.current = self.entries.get(target).map(|entry| entry.id);
        if self.current.is_none() {
            return Effect::Stopped;
        }
        Effect::Selected(if forward { "NextItem" } else { "PreviousItem" }, 0)
    }

    fn index(&self, id: Uuid) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == id)
    }

    pub(super) fn items(&self) -> Vec<Uuid> {
        self.entries.iter().map(|entry| entry.item).collect()
    }

    pub(super) fn current(&self) -> Option<Uuid> {
        self.current
    }

    pub(super) fn current_item(&self) -> Option<Uuid> {
        self.current
            .and_then(|id| self.index(id))
            .map(|index| self.entries[index].item)
    }

    pub(super) fn data(&self, reason: &str, ticks: i64, playing: bool, updated: &str) -> Value {
        let playlist: Vec<_> = self
            .entries
            .iter()
            .map(|entry| {
                json!({
                    "ItemId":entry.item.as_simple(), "PlaylistItemId":entry.id.as_simple()
                })
            })
            .collect();
        let index = self
            .current
            .and_then(|id| self.index(id))
            .map_or(-1, |i| i as i64);
        let mode = if self.sorted.is_some() {
            Shuffle::Shuffle
        } else {
            Shuffle::Sorted
        };
        json!({
            "Reason":reason, "PlayingItemIndex":index, "StartPositionTicks":ticks,
            "IsPlaying":playing, "LastUpdate":updated, "ShuffleMode":mode,
            "RepeatMode":self.repeat, "Playlist":playlist
        })
    }
}

#[cfg(test)]
mod tests;
