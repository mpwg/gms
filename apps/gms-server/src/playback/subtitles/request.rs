// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 subtitle stream paths and legacy query parameters.

use super::{Format, Subtitle};
use crate::validation;
use axum::{http::StatusCode, response::Result as HttpResult};
use gms_files::subtitles::webvtt::Window;
use serde_json::json;
use std::str::FromStr;
use uuid::Uuid;

pub(super) struct Output {
    pub format: Format,
    pub window: Option<Window>,
}

pub(super) fn format(ext: &str) -> Option<Format> {
    match ext.to_ascii_lowercase().as_str() {
        "srt" => Some(Format::Srt),
        "vtt" => Some(Format::WebVtt),
        "ass" => Some(Format::Ass),
        "sup" => Some(Format::Pgs),
        _ => None,
    }
}

fn invalid(key: &str) -> axum::response::Response {
    validation::invalid(json!({(key): ["The supplied value is invalid."]}))
}

fn parse<T: FromStr>(key: &str, value: &str) -> HttpResult<T> {
    value.parse().map_err(|_| invalid(key).into())
}

fn ticks(key: &str, value: &str) -> HttpResult<u64> {
    u64::try_from(parse::<i64>(key, value)?).map_err(|_| invalid(key).into())
}

// The deprecated start, format and index query fields override path values.
// Never let a query parameter change the item or source being authorized.
pub(super) fn stream(target: &mut Subtitle, query: &str) -> HttpResult<Output> {
    let (_, ext) = target
        .stream
        .split_once('.')
        .filter(|(prefix, _)| prefix.eq_ignore_ascii_case("stream"))
        .ok_or(StatusCode::NOT_FOUND)?;
    let mut format = format(ext);
    let mut window = Window::default();
    let mut timed = target.ticks.is_some();
    if let Some(raw) = &target.ticks {
        window.start_ticks = ticks("routeStartPositionTicks", raw)?;
    }

    const KEYS: [&str; 8] = [
        "itemId",
        "mediaSourceId",
        "index",
        "format",
        "startPositionTicks",
        "endPositionTicks",
        "copyTimestamps",
        "addVttTimeMap",
    ];
    let mut seen = [false; KEYS.len()];
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let Some(index) = KEYS.iter().position(|key| name.eq_ignore_ascii_case(key)) else {
            continue;
        };
        let key = KEYS[index];
        if std::mem::replace(&mut seen[index], true) {
            return Err(invalid(key).into());
        }
        match key {
            "itemId" | "mediaSourceId" => {
                let expected = if key == "itemId" {
                    target.item
                } else {
                    target.source
                };
                if parse::<Uuid>(key, &value)? != expected {
                    return Err(StatusCode::NOT_FOUND.into());
                }
            }
            "index" => target.index = parse(key, &value)?,
            "format" => format = self::format(&value),
            _ => {
                timed = true;
                match key {
                    "startPositionTicks" => window.start_ticks = ticks(key, &value)?,
                    "endPositionTicks" => window.end_ticks = Some(ticks(key, &value)?),
                    "copyTimestamps" => {
                        window.copy_timestamps = parse(key, &value.to_ascii_lowercase())?
                    }
                    "addVttTimeMap" => {
                        window.add_time_map = parse(key, &value.to_ascii_lowercase())?
                    }
                    _ => unreachable!(),
                }
            }
        }
    }
    Ok(Output {
        format: format.ok_or(StatusCode::NOT_FOUND)?,
        window: timed.then_some(window),
    })
}
