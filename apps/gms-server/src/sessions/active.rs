// SPDX-License-Identifier: AGPL-3.0-or-later

//! Session visibility and client reports are scoped to active API logins.

use super::{capabilities, control, current, initial_capabilities, session_status, socket};
use crate::{admin, validation};
use axum::{
    Extension, Json, Router,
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
        .merge(control::routes())
        .route("/socket", get(socket::upgrade))
        .layer(Extension(socket::Connections::default()))
        .route_layer(map_response(admin::no_store))
}

fn describe(row: Active, control: bool) -> Value {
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
        "AdditionalUsers": row.members.into_iter().map(|member|json!({
            "UserId":member.user_id.as_simple(),"UserName":member.username
        })).collect::<Vec<_>>(),
        "NowPlayingQueue": [],
        "PlayableMediaTypes": capabilities["PlayableMediaTypes"],
        "SupportedCommands": capabilities["SupportedCommands"],
        "SupportsMediaControl": control,
        "SupportsRemoteControl": control,
    });
    info["Capabilities"] = capabilities;
    let describe_item = |id, name: &str, kind: &str| {
        let mut item = crate::browse::base_item(id, name, kind);
        item["ServerId"] = json!(row.server_id.as_simple());
        item
    };
    if let Some(viewing) = row.viewing {
        info["NowViewingItem"] = describe_item(viewing.item_id, &viewing.name, &viewing.kind);
    }
    if let Some(playing) = row.playing {
        let state = playing.state.0;
        info["NowPlayingItem"] = describe_item(playing.item_id, &playing.name, &playing.kind);
        let play = &mut info["PlayState"];
        play["MediaSourceId"] = json!(playing.file_id.as_simple());
        play["PositionTicks"] = playing.position_ticks.unwrap_or_default().into();
        play["CanSeek"] = state.can_seek.into();
        play["IsPaused"] = state.is_paused.into();
        play["IsMuted"] = state.is_muted.into();
        if let Some(method) = state.play_method {
            play["PlayMethod"] = json!(method);
        }
    }
    info
}

async fn list(
    State(pool): State<PgPool>,
    Extension(sockets): Extension<socket::Connections>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> HttpResult<Json<Vec<Value>>> {
    let actor = current(&pool, &headers).await?;
    let mut errors = Map::new();
    let mut device = None;
    let mut seconds = 0;
    let mut controller = None;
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
            if let Ok(user) = Uuid::parse_str(value.trim()) {
                controller = Some(user);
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
    if controller.is_some_and(|user| user != actor.user_id) {
        return Ok(Json(Vec::new()));
    }
    let rows = active_sessions::list(&pool, &actor, device.as_deref(), seconds)
        .await
        .map_err(session_status)?;
    let mut result = Vec::new();
    for row in rows {
        let control = row
            .capabilities
            .as_ref()
            .is_some_and(|caps| caps["SupportsMediaControl"] == true)
            && sockets.contains(row.id);
        if controller.is_none() || control {
            result.push(describe(row, control));
        }
    }
    Ok(Json(result))
}
