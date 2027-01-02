// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 SyncPlay playback requests.

use crate::validation;
use axum::{
    body::Bytes, extract::rejection::BytesRejection, http::HeaderMap,
    response::Result as HttpResult,
};
use chrono::{DateTime, Utc};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeOwned, Error, IntoDeserializer},
};
use serde_json::json;
use uuid::Uuid;

pub(super) const MAX_QUEUE: usize = 256;

#[expect(
    clippy::enum_variant_names,
    reason = "The variants are the Jellyfin GroupRepeatMode wire names."
)]
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) enum Repeat {
    RepeatOne,
    RepeatAll,
    RepeatNone,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) enum Shuffle {
    Sorted,
    Shuffle,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    #[serde(rename = "PlaylistItemId", alias = "playlistItemId")]
    pub(super) id: Uuid,
    #[serde(
        rename = "PositionTicks",
        alias = "positionTicks",
        default,
        deserialize_with = "nonnegative"
    )]
    pub(super) ticks: i64,
    #[serde(rename = "IsPlaying", alias = "isPlaying", default)]
    pub(super) playing: bool,
    #[serde(rename = "When", alias = "when", deserialize_with = "timestamp")]
    pub(super) when: DateTime<Utc>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    SetNewQueue {
        items: Vec<Uuid>,
        index: usize,
        ticks: i64,
    },
    Queue {
        items: Vec<Uuid>,
        next: bool,
    },
    MovePlaylistItem {
        id: Uuid,
        index: usize,
    },
    RemoveFromPlaylist {
        ids: Vec<Uuid>,
        clear: bool,
        clear_playing: bool,
    },
    SetPlaylistItem(Uuid),
    NextItem(Uuid),
    PreviousItem(Uuid),
    SetRepeatMode(Repeat),
    SetShuffleMode(Shuffle),
    Seek(i64),
    Ping(i64),
    SetIgnoreWait(bool),
    Ready(Report),
    Buffering(Report),
    Pause,
    Stop,
    Unpause,
}

fn nonnegative<'de, D: Deserializer<'de>>(input: D) -> Result<i64, D::Error> {
    i64::try_from(u64::deserialize(input)?).map_err(D::Error::custom)
}

fn timestamp<'de, D: Deserializer<'de>>(input: D) -> Result<DateTime<Utc>, D::Error> {
    DateTime::parse_from_rfc3339(&String::deserialize(input)?)
        .map(|when| when.to_utc())
        .map_err(D::Error::custom)
}

// The group APIs require mode names to be JSON strings.
fn mode<'de, D: Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<T, D::Error> {
    T::deserialize(String::deserialize(input)?.into_deserializer())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Mode<T: DeserializeOwned> {
    #[serde(alias = "mode", deserialize_with = "mode")]
    mode: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Play {
    #[serde(alias = "playingQueue")]
    playing_queue: Vec<Uuid>,
    #[serde(alias = "playingItemPosition", default)]
    playing_item_position: usize,
    #[serde(
        alias = "startPositionTicks",
        default,
        deserialize_with = "nonnegative"
    )]
    start_position_ticks: i64,
}

#[derive(Default, Deserialize)]
enum QueueMode {
    #[default]
    Queue,
    QueueNext,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Queue {
    #[serde(alias = "itemIds")]
    item_ids: Vec<Uuid>,
    #[serde(alias = "mode", default, deserialize_with = "mode")]
    mode: QueueMode,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Move {
    #[serde(alias = "playlistItemId")]
    playlist_item_id: Uuid,
    #[serde(alias = "newIndex", default)]
    new_index: usize,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
struct Remove {
    #[serde(alias = "playlistItemIds")]
    playlist_item_ids: Vec<Uuid>,
    #[serde(alias = "clearPlaylist")]
    clear_playlist: bool,
    #[serde(alias = "clearPlayingItem")]
    clear_playing_item: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Item {
    #[serde(alias = "playlistItemId")]
    playlist_item_id: Uuid,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Seek {
    #[serde(alias = "positionTicks", default, deserialize_with = "nonnegative")]
    position_ticks: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Ping {
    #[serde(alias = "ping", default, deserialize_with = "nonnegative")]
    ping: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct IgnoreWait {
    #[serde(alias = "ignoreWait", default)]
    ignore_wait: bool,
}

struct Request<'a> {
    headers: &'a HeaderMap,
    body: Bytes,
}

impl Request<'_> {
    fn data<T: DeserializeOwned>(self) -> HttpResult<T> {
        Ok(validation::object(
            self.headers,
            Ok(self.body),
            "requestData",
        )?)
    }
}

fn batch(field: &str, ids: Vec<Uuid>, allow_empty: bool) -> HttpResult<Vec<Uuid>> {
    let min = if allow_empty { 0 } else { 1 };
    if !(min..=MAX_QUEUE).contains(&ids.len()) {
        return Err(validation::invalid(json!({
            (field): [format!("Expected {min} to {MAX_QUEUE} playlist entries.")]
        }))
        .into());
    }
    Ok(ids)
}

pub(super) fn parse(
    action: &str,
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<Action> {
    let request = Request {
        headers,
        body: body.map_err(|error| error.status())?,
    };
    Ok(match action {
        "SetNewQueue" => {
            let play: Play = request.data()?;
            let items = batch("PlayingQueue", play.playing_queue, false)?;
            if play.playing_item_position >= items.len() {
                return Err(validation::invalid(
                    json!({"PlayingItemPosition":["Expected an index in the queue."]}),
                )
                .into());
            }
            Action::SetNewQueue {
                items,
                index: play.playing_item_position,
                ticks: play.start_position_ticks,
            }
        }
        "Queue" => {
            let queue: Queue = request.data()?;
            Action::Queue {
                items: batch("ItemIds", queue.item_ids, false)?,
                next: matches!(queue.mode, QueueMode::QueueNext),
            }
        }
        "MovePlaylistItem" => {
            let item: Move = request.data()?;
            if item.new_index >= MAX_QUEUE {
                return Err(validation::invalid(
                    json!({"NewIndex":["Expected an index in the queue."]}),
                )
                .into());
            }
            Action::MovePlaylistItem {
                id: item.playlist_item_id,
                index: item.new_index,
            }
        }
        "RemoveFromPlaylist" => {
            let remove: Remove = request.data()?;
            Action::RemoveFromPlaylist {
                ids: batch(
                    "PlaylistItemIds",
                    remove.playlist_item_ids,
                    remove.clear_playlist,
                )?,
                clear: remove.clear_playlist,
                clear_playing: remove.clear_playing_item,
            }
        }
        "SetPlaylistItem" => Action::SetPlaylistItem(request.data::<Item>()?.playlist_item_id),
        "NextItem" => Action::NextItem(request.data::<Item>()?.playlist_item_id),
        "PreviousItem" => Action::PreviousItem(request.data::<Item>()?.playlist_item_id),
        "SetRepeatMode" => Action::SetRepeatMode(request.data::<Mode<Repeat>>()?.mode),
        "SetShuffleMode" => Action::SetShuffleMode(request.data::<Mode<Shuffle>>()?.mode),
        "Seek" => Action::Seek(request.data::<Seek>()?.position_ticks),
        "Ping" => Action::Ping(request.data::<Ping>()?.ping),
        "SetIgnoreWait" => Action::SetIgnoreWait(request.data::<IgnoreWait>()?.ignore_wait),
        "Ready" => Action::Ready(request.data()?),
        "Buffering" => Action::Buffering(request.data()?),
        "Pause" => Action::Pause,
        "Stop" => Action::Stop,
        "Unpause" => Action::Unpause,
        _ => return Err(validation::not_found().into()),
    })
}

#[cfg(test)]
mod tests;
