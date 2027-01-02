// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 media control and viewing queries. Keep item and source
//! IDs typed until the caller has checked access to them.

use super::{capabilities::canonical, command_input::Command};
use crate::{progress::ITEM_KINDS, validation};
use axum::response::Result as HttpResult;
use gms_store::session_control::Media;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::BTreeMap;
use uuid::Uuid;

const PLAY_COMMANDS: &[&str] = &[
    "PlayNow",
    "PlayNext",
    "PlayLast",
    "PlayInstantMix",
    "PlayShuffle",
];
const MAX_ITEMS: usize = 256;
const MAX_NAME_BYTES: usize = 1024;

struct Query<'a> {
    fields: Vec<(Cow<'a, str>, Cow<'a, str>)>,
    errors: Map<String, Value>,
}

impl<'a> Query<'a> {
    fn new(raw: Option<&'a str>) -> Self {
        Self {
            fields: url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()).collect(),
            errors: Map::new(),
        }
    }

    fn optional<T>(&mut self, key: &str, parse: impl FnOnce(&str) -> Option<T>) -> Option<T> {
        let mut matches = self
            .fields
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(key));
        let (_, value) = matches.next()?;
        let error = if matches.next().is_some() {
            json!(["Specify one value."])
        } else if let Some(parsed) = parse(value) {
            return Some(parsed);
        } else {
            validation::invalid_value(value)
        };
        self.errors.insert(key.to_owned(), error);
        None
    }

    fn required<T>(&mut self, key: &str, parse: impl FnOnce(&str) -> Option<T>) -> Option<T> {
        let value = self.optional(key, parse);
        if value.is_none() {
            self.errors
                .entry(key)
                .or_insert_with(|| json!([format!("The {key} field is required.")]));
        }
        value
    }

    fn item_ids(&mut self) -> Vec<Uuid> {
        // The reference skips invalid entries, even if none remain.
        let ids: Vec<_> = self
            .fields
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("itemIds"))
            .flat_map(|(_, value)| value.split(','))
            .filter_map(uuid)
            .take(MAX_ITEMS + 1)
            .collect();
        if ids.len() > MAX_ITEMS {
            self.errors.insert(
                "itemIds".into(),
                json!([format!("Specify at most {MAX_ITEMS} items.")]),
            );
        }
        ids
    }
}

fn uuid(value: &str) -> Option<Uuid> {
    Uuid::parse_str(value.trim()).ok()
}

/// The full general-command route can carry the same item and file IDs as
/// the dedicated Play and DisplayContent routes. Check every ID before
/// forwarding the original arguments, including mixed-case keys.
pub(super) fn arguments(fields: &BTreeMap<String, String>) -> HttpResult<Media> {
    let mut media = Media::default();
    for (name, value) in fields {
        let invalid = || validation::invalid(json!({"Arguments":["Invalid media reference."]}));
        if name.eq_ignore_ascii_case("ItemId") {
            media.items.push(uuid(value).ok_or_else(invalid)?);
        } else if name.eq_ignore_ascii_case("ItemIds") {
            for id in value.split(',') {
                media.items.push(uuid(id).ok_or_else(invalid)?);
            }
        } else if name.eq_ignore_ascii_case("MediaSourceId") {
            if media.source.is_some() {
                return Err(invalid().into());
            }
            media.source = Some(uuid(value).ok_or_else(invalid)?);
        }
        if media.items.len() > MAX_ITEMS {
            return Err(invalid().into());
        }
    }
    Ok(media)
}

pub(super) struct Play {
    ids: Vec<Uuid>,
    source: Option<Uuid>,
    name: &'static str,
    audio: Option<i32>,
    subtitle: Option<i32>,
    start: Option<i32>,
    ticks: Option<i64>,
}

pub(super) fn play(query: Option<&str>) -> HttpResult<Play> {
    let mut fields = Query::new(query);
    let name = fields.required("playCommand", |s| canonical(s, PLAY_COMMANDS));
    let ids = fields.item_ids();
    let source = fields.optional("mediaSourceId", uuid);
    let audio = fields.optional("audioStreamIndex", |s| s.trim().parse().ok());
    let subtitle = fields.optional("subtitleStreamIndex", |s| s.trim().parse().ok());
    let start = fields.optional("startIndex", |s| s.trim().parse().ok());
    let ticks = fields.optional("startPositionTicks", |s| s.trim().parse().ok());
    match name {
        Some(name) if fields.errors.is_empty() => Ok(Play {
            ids,
            source,
            name,
            audio,
            subtitle,
            start,
            ticks,
        }),
        _ => Err(validation::invalid(fields.errors.into()).into()),
    }
}

impl Play {
    pub(super) fn command(self, actor: Uuid) -> Command {
        let mut data = json!({
            "PlayCommand": self.name,
            "ItemIds": self.ids.iter().map(Uuid::as_simple).collect::<Vec<_>>(),
            "ControllingUserId": actor.as_simple(),
        });
        if let Some(source) = self.source {
            data["MediaSourceId"] = json!(source.as_simple());
        }
        for (key, index) in [
            ("AudioStreamIndex", self.audio),
            ("SubtitleStreamIndex", self.subtitle),
            ("StartIndex", self.start),
        ] {
            if let Some(index) = index {
                data[key] = index.into();
            }
        }
        if let Some(ticks) = self.ticks {
            data["StartPositionTicks"] = ticks.into();
        }
        Command {
            kind: "Play",
            data,
            media: Media {
                items: self.ids,
                source: self.source,
            },
        }
    }
}

pub(super) struct Display {
    item: Uuid,
    kind: &'static str,
    name: String,
}

pub(super) fn display(query: Option<&str>) -> HttpResult<Display> {
    let mut fields = Query::new(query);
    let item = fields.required("itemId", uuid);
    let kind = fields.required("itemType", |s| canonical(s, ITEM_KINDS));
    let name = fields.required("itemName", |s| {
        (s.len() <= MAX_NAME_BYTES && !s.trim().is_empty() && !s.contains(char::is_control))
            .then(|| s.to_owned())
    });
    match (item, kind, name) {
        (Some(item), Some(kind), Some(name)) if fields.errors.is_empty() => {
            Ok(Display { item, kind, name })
        }
        _ => Err(validation::invalid(fields.errors.into()).into()),
    }
}

impl Display {
    pub(super) fn command(self) -> Command {
        Command {
            media: Media {
                items: vec![self.item],
                source: None,
            },
            kind: "GeneralCommand",
            data: json!({
                "Name": "DisplayContent",
                "Arguments": {"ItemId": self.item.as_simple(), "ItemType": self.kind, "ItemName": self.name},
                "ControllingUserId": Uuid::nil().as_simple(),
            }),
        }
    }
}

pub(super) fn viewing(query: Option<&str>) -> HttpResult<(Option<String>, Uuid)> {
    let mut fields = Query::new(query);
    let session = fields
        .optional("sessionId", |s| Some(s.trim().to_owned()))
        .filter(|s| !s.is_empty());
    let item = fields.required("itemId", uuid);
    match item {
        Some(item) if fields.errors.is_empty() => Ok((session, item)),
        _ => Err(validation::invalid(fields.errors.into()).into()),
    }
}

#[cfg(test)]
mod tests;
