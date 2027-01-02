// SPDX-License-Identifier: AGPL-3.0-or-later

//! Session visibility and client reports are scoped to active API logins.

use super::{capabilities, current, initial_capabilities, session_status};
use crate::{admin, validation};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, RawQuery, State},
    http::HeaderMap,
    middleware::map_response,
    response::Result as HttpResult,
    routing::{get, post},
};
use gms_store::active_sessions::{self, Active};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Sessions", get(list))
        .route("/Sessions/Capabilities", post(capabilities::query))
        .route("/Sessions/Capabilities/Full", post(capabilities::full))
        .route_layer(DefaultBodyLimit::max(64 * 1024))
        .route_layer(map_response(admin::no_store))
}

fn describe(row: Active) -> Value {
    let capabilities = row.capabilities.unwrap_or_else(initial_capabilities);
    let mut info = json!({
        "Id": row.id.as_simple(),
        "UserId": row.user_id.as_simple(),
        "UserName": row.username,
        "ServerId": row.server_id.as_simple(),
        "DeviceId": row.external_id,
        "DeviceName": row.custom_name.as_ref().unwrap_or(&row.device_name),
        "HasCustomDeviceName": row.custom_name.is_some(),
        "Client": row.app_name,
        "ApplicationVersion": row.app_version,
        "LastActivityDate": row.last_activity,
        "LastPlaybackCheckIn": row.last_playback.as_deref().unwrap_or("0001-01-01T00:00:00.0000000Z"),
        "IsActive": true,
        "PlayState": {"CanSeek":false,"IsPaused":false,"IsMuted":false,
                      "RepeatMode":"RepeatNone","PlaybackOrder":"Default"},
        "AdditionalUsers": [],
        "NowPlayingQueue": [],
        "PlayableMediaTypes": capabilities["PlayableMediaTypes"],
        "SupportedCommands": capabilities["SupportedCommands"],
        "SupportsMediaControl": false,
        "SupportsRemoteControl": false,
    });
    info["Capabilities"] = capabilities;
    info
}

async fn list(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> HttpResult<Json<Vec<Value>>> {
    let actor = current(&pool, &headers).await?;
    let mut errors = Map::new();
    let mut device = None;
    let mut seconds = 0;
    let mut controllable = false;
    for (key, value) in url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
    {
        if value.trim().is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("deviceId") {
            if value.contains('\0') {
                errors.insert("deviceId".into(), validation::invalid_value(&value));
            }
            device = Some(value.into_owned());
        } else if key.eq_ignore_ascii_case("activeWithinSeconds") {
            if let Ok(window) = value.trim().parse::<i32>() {
                seconds = window;
            } else {
                errors.insert(
                    "activeWithinSeconds".into(),
                    validation::invalid_value(&value),
                );
            }
        } else if key.eq_ignore_ascii_case("controllableByUserId") {
            if Uuid::parse_str(value.trim()).is_ok() {
                controllable = true;
            } else {
                errors.insert(
                    "controllableByUserId".into(),
                    validation::invalid_value(&value),
                );
            }
        }
    }
    if !errors.is_empty() {
        return Err(validation::invalid(errors.into()).into());
    }
    // A media-control declaration alone does not establish a command channel.
    if controllable {
        return Ok(Json(Vec::new()));
    }
    let rows = active_sessions::list(&pool, &actor, device.as_deref(), seconds)
        .await
        .map_err(session_status)?;
    Ok(Json(rows.into_iter().map(describe).collect()))
}
