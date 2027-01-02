// SPDX-License-Identifier: AGPL-3.0-or-later

//! Validate Jellyfin 12.4.0 remote commands before WebSocket delivery.

use std::collections::BTreeMap;

use super::capabilities::{COMMANDS, canonical};
use crate::validation;
use axum::{
    body::Bytes, extract::rejection::BytesRejection, http::HeaderMap,
    response::Result as HttpResult,
};
use gms_store::session_control::Media;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

// PlaystateCommand from the public 12.4.0 OpenAPI document.
const PLAYSTATE: &[&str] = &[
    "Stop",
    "Pause",
    "Unpause",
    "NextTrack",
    "PreviousTrack",
    "Seek",
    "Rewind",
    "FastForward",
    "PlayPause",
];

pub(super) struct Command {
    pub(super) media: Media,
    pub(super) kind: &'static str,
    pub(super) data: Value,
}

fn path_command(input: &str, allowed: &'static [&str]) -> HttpResult<&'static str> {
    canonical(input, allowed).ok_or_else(|| {
        validation::invalid(json!({"command":validation::invalid_value(input)})).into()
    })
}

pub(super) fn playstate(actor: Uuid, command: &str, query: Option<&str>) -> HttpResult<Command> {
    let name = path_command(command, PLAYSTATE)?;
    let mut ticks = None;
    let mut has_controller = false;
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        if key.eq_ignore_ascii_case("seekPositionTicks") {
            if ticks.is_some() {
                return Err(validation::invalid(
                    json!({"seekPositionTicks":["Specify one position."]}),
                )
                .into());
            }
            ticks = Some(value.trim().parse::<i64>().map_err(|_| {
                validation::invalid(json!({"seekPositionTicks":validation::invalid_value(&value)}))
            })?);
        } else if key.eq_ignore_ascii_case("controllingUserId") {
            if has_controller || validation::path_id("controllingUserId", &value)? != actor {
                return Err(validation::invalid(json!({
                    "controllingUserId":["Specify only the authenticated user."]
                }))
                .into());
            }
            has_controller = true;
        }
    }

    let mut data = json!({"Command":name,"ControllingUserId":actor.as_simple()});
    if let Some(position) = ticks {
        data["SeekPositionTicks"] = position.into();
    }
    Ok(Command {
        media: Media::default(),
        kind: "Playstate",
        data,
    })
}

fn general_command(
    actor: Uuid,
    name: &str,
    arguments: BTreeMap<String, String>,
) -> HttpResult<Command> {
    let media = super::media_request::arguments(&arguments)?;
    Ok(Command {
        media,
        kind: "GeneralCommand",
        data: json!({"Name":name, "Arguments":arguments, "ControllingUserId":actor.as_simple()}),
    })
}

pub(super) fn general(actor: Uuid, command: &str) -> HttpResult<Command> {
    general_command(actor, path_command(command, COMMANDS)?, BTreeMap::new())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct GeneralCommand {
    #[serde(alias = "name", default = "default_name")]
    name: String,
    #[serde(alias = "arguments", default)]
    arguments: BTreeMap<String, String>,
    #[serde(alias = "controllingUserId")]
    controlling_user_id: Option<Uuid>,
}

fn default_name() -> String {
    "MoveUp".into()
}

pub(super) fn full(
    actor: Uuid,
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<Command> {
    let input: GeneralCommand = validation::object(headers, body, "command")?;
    let name = canonical(&input.name, COMMANDS).ok_or_else(|| {
        validation::invalid(json!({
            "$.Name":["Invalid command name."],
            "command":["The command field is required."]
        }))
    })?;
    if input.controlling_user_id.is_some_and(|id| id != actor) {
        return Err(validation::invalid(json!({
            "ControllingUserId":["Specify only the authenticated user."]
        }))
        .into());
    }
    general_command(actor, name, input.arguments)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct MessageCommand {
    #[serde(alias = "header")]
    header: Option<String>,
    #[serde(alias = "text")]
    text: Option<String>,
    #[serde(alias = "timeoutMs")]
    timeout_ms: Option<i64>,
}

pub(super) fn message(
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<Command> {
    let input: MessageCommand = validation::object(headers, body, "command")?;
    let text = input
        .text
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| validation::missing("Text", false))?;
    let header = input.header.unwrap_or_else(|| "Message from Server".into());
    let mut arguments = BTreeMap::from([("Header".into(), header), ("Text".into(), text)]);
    if let Some(timeout) = input.timeout_ms {
        arguments.insert("TimeoutMs".into(), timeout.to_string());
    }
    // The dedicated Message endpoint reports a server-originated command.
    general_command(Uuid::nil(), "DisplayMessage", arguments)
}

#[cfg(test)]
mod tests;
