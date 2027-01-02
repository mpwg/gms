// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 accepts repeated or comma-delimited query lists.
//! A Full report instead rejects unknown enum values and defaults both flags to false.

use super::{current, session_status};
use crate::{progress::MEDIA_TYPES, validation};
use axum::{
    body::Bytes,
    extract::{RawQuery, State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::Result as HttpResult,
};
use gms_store::{
    active_sessions,
    client_profile::{DeviceProfile, optional_profile},
    sessions::{Session, SessionError},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

// GeneralCommandType from the public 12.4.0 OpenAPI document.
pub(super) const COMMANDS: &[&str] = &[
    "MoveUp",
    "MoveDown",
    "MoveLeft",
    "MoveRight",
    "PageUp",
    "PageDown",
    "PreviousLetter",
    "NextLetter",
    "ToggleOsd",
    "ToggleContextMenu",
    "Select",
    "Back",
    "TakeScreenshot",
    "SendKey",
    "SendString",
    "GoHome",
    "GoToSettings",
    "VolumeUp",
    "VolumeDown",
    "Mute",
    "Unmute",
    "ToggleMute",
    "SetVolume",
    "SetAudioStreamIndex",
    "SetSubtitleStreamIndex",
    "ToggleFullscreen",
    "DisplayContent",
    "GoToSearch",
    "DisplayMessage",
    "SetRepeatMode",
    "ChannelUp",
    "ChannelDown",
    "Guide",
    "ToggleStats",
    "PlayMediaSource",
    "PlayTrailers",
    "SetShuffleQueue",
    "PlayState",
    "PlayNext",
    "ToggleOsdMenu",
    "Play",
    "SetMaxStreamingBitrate",
    "SetPlaybackOrder",
];

#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
struct Capabilities {
    #[serde(alias = "playableMediaTypes")]
    playable_media_types: Vec<String>,
    #[serde(alias = "supportedCommands")]
    supported_commands: Vec<String>,
    #[serde(alias = "supportsMediaControl")]
    supports_media_control: bool,
    #[serde(alias = "supportsPersistentIdentifier")]
    supports_persistent_identifier: bool,
    #[serde(alias = "appStoreUrl", skip_serializing_if = "Option::is_none")]
    app_store_url: Option<String>,
    #[serde(alias = "iconUrl", skip_serializing_if = "Option::is_none")]
    icon_url: Option<String>,
    #[serde(
        alias = "deviceProfile",
        default,
        deserialize_with = "optional_profile",
        skip_serializing_if = "Option::is_none"
    )]
    device_profile: Option<DeviceProfile>,
}

pub(super) fn canonical<'a>(input: &str, allowed: &'a [&str]) -> Option<&'a str> {
    allowed
        .iter()
        .copied()
        .find(|value| value.eq_ignore_ascii_case(input.trim()))
}

fn append(values: &mut Vec<String>, raw: &str, allowed: &[&str]) {
    values.extend(
        raw.split(',')
            .filter_map(|v| canonical(v, allowed))
            .map(str::to_owned),
    );
}

fn normalize(values: &mut [String], allowed: &[&str]) -> HttpResult<()> {
    for (i, input) in values.iter_mut().enumerate() {
        let Some(value) = canonical(input, allowed) else {
            return Err(validation::invalid(json!({
                (format!("$[{i}]")):["Invalid enumeration value."],
                "capabilities":["The capabilities field is required."],
            }))
            .into());
        };
        value.clone_into(input);
    }
    Ok(())
}

fn flag(name: &str, value: &str, errors: &mut Map<String, Value>) -> bool {
    if value.trim().eq_ignore_ascii_case("true") {
        return true;
    }
    if !value.trim().eq_ignore_ascii_case("false") {
        errors.insert(name.to_owned(), validation::invalid_value(value));
    }
    false
}

pub(super) async fn query(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let mut report = Capabilities {
        supports_persistent_identifier: true,
        ..Capabilities::default()
    };
    let mut errors = Map::new();
    for (key, value) in url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
    {
        match key.to_ascii_lowercase().as_str() {
            "playablemediatypes" => append(&mut report.playable_media_types, &value, MEDIA_TYPES),
            "supportedcommands" => append(&mut report.supported_commands, &value, COMMANDS),
            "supportsmediacontrol" => {
                report.supports_media_control = flag("supportsMediaControl", &value, &mut errors)
            }
            "supportspersistentidentifier" => {
                report.supports_persistent_identifier =
                    flag("supportsPersistentIdentifier", &value, &mut errors)
            }
            _ => {}
        }
    }
    if !errors.is_empty() {
        return Err(validation::invalid(errors.into()).into());
    }
    save(&pool, &actor, query.as_deref(), report).await
}

pub(super) async fn full(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let mut report: Capabilities = validation::object(&headers, body, "capabilities")?;
    normalize(&mut report.playable_media_types, MEDIA_TYPES)?;
    normalize(&mut report.supported_commands, COMMANDS)?;
    save(&pool, &actor, query.as_deref(), report).await
}

async fn save(
    pool: &PgPool,
    actor: &Session,
    query: Option<&str>,
    report: Capabilities,
) -> HttpResult<StatusCode> {
    let mut ids = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .filter(|(key, _)| key.eq_ignore_ascii_case("id"));
    let first = ids.next();
    if ids.next().is_some() {
        return Err(validation::invalid(json!({"id":["Specify one session ID."]})).into());
    }
    let missing = || {
        (
            StatusCode::NOT_FOUND,
            [(CONTENT_TYPE, "text/plain")],
            "Error processing request.",
        )
    };
    let target = match first {
        Some((_, id)) if !id.trim().is_empty() => Uuid::parse_str(&id).map_err(|_| missing())?,
        _ => actor.id,
    };
    let payload = serde_json::to_value(report).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    match active_sessions::report_to(pool, actor, target, &payload).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(missing().into()),
        Err(SessionError::InvalidDevice) => Err(validation::invalid(json!({
            "capabilities":["Invalid or oversized capabilities."]
        }))
        .into()),
        Err(error) => Err(session_status(error).into()),
    }
}
