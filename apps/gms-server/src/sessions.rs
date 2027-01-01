// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{ApiResult, authorization};
use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
};
use gms_store::{
    accounts::Role,
    sessions::{self, Device, Session, SessionError},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Credentials {
    #[serde(alias = "username")]
    username: String,
    #[serde(alias = "pw")]
    pw: String,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct User {
    name: String,
    id: String,
    server_id: String,
    last_login_date: String,
    last_activity_date: String,
    configuration: Value,
    has_password: bool,
    has_configured_password: bool,
    has_configured_easy_password: bool,
    enable_auto_login: bool,
    policy: Policy,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Policy {
    is_administrator: bool,
    is_disabled: bool,
    enable_all_folders: bool,
    enabled_folders: Vec<String>,
    enable_all_devices: bool,
    authentication_provider_id: &'static str,
    password_reset_provider_id: &'static str,
}

fn session_status(error: SessionError) -> StatusCode {
    match error {
        SessionError::InvalidDevice => StatusCode::BAD_REQUEST,
        SessionError::Unauthorized => StatusCode::UNAUTHORIZED,
        SessionError::Forbidden => StatusCode::FORBIDDEN,
        SessionError::Unavailable => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn user(pool: &PgPool, session: &Session) -> ApiResult<User> {
    let profile = sessions::profile(pool, session)
        .await
        .map_err(session_status)?;
    let admin = profile.role == Role::Admin;
    Ok(User {
        name: profile.username,
        id: profile.user_id.simple().to_string(),
        server_id: profile.server_id.simple().to_string(),
        last_login_date: profile.last_login,
        last_activity_date: profile.last_activity,
        configuration: json!({
            "PlayDefaultAudioTrack":true,"SubtitleMode":"Default",
            "SubtitleLanguagePreference":"","DisplayMissingEpisodes":false,
            "GroupedFolders":[],"DisplayCollectionsView":false,
            "EnableLocalPassword":false,"OrderedViews":[],
            "LatestItemsExcludes":[],"MyMediaExcludes":[],
            "HidePlayedInLatest":true,"RememberAudioSelections":true,
            "RememberSubtitleSelections":true,"EnableNextEpisodeAutoPlay":true
        }),
        has_password: profile.has_password,
        has_configured_password: profile.has_password,
        has_configured_easy_password: false,
        enable_auto_login: false,
        policy: Policy {
            is_administrator: admin,
            is_disabled: false,
            enable_all_folders: admin,
            enabled_folders: profile
                .libraries
                .iter()
                .map(|id| id.simple().to_string())
                .collect(),
            enable_all_devices: true,
            authentication_provider_id: "Gms.Local",
            password_reset_provider_id: "Gms.Local",
        },
    })
}

pub async fn authenticate(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    body: Result<Json<Credentials>, JsonRejection>,
) -> Response {
    match login(pool, headers, body).await {
        Ok(response) => response.into_response(),
        Err(
            status @ (StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
        ) => (
            status,
            [(CONTENT_TYPE, "text/plain")],
            "Error processing request.",
        )
            .into_response(),
        Err(status) => status.into_response(),
    }
}

async fn login(
    pool: PgPool,
    headers: HeaderMap,
    body: Result<Json<Credentials>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let auth = authorization::parse(&headers)?;
    let Json(dto) = body.map_err(|_| StatusCode::BAD_REQUEST)?;
    let device = Device {
        id: auth.device_id.as_deref().ok_or(StatusCode::BAD_REQUEST)?,
        name: auth.device.as_deref().unwrap_or_default(),
    };
    let login = sessions::authenticate(&pool, &dto.username, dto.pw, device)
        .await
        .map_err(session_status)?;
    let session = login.session;
    let current = user(&pool, &session).await?;
    Ok(Json(json!({
        "User":current,
        "SessionInfo":{
            "Id":session.id.simple().to_string(),
            "UserId":current.id,
            "UserName":current.name,
            "ServerId":current.server_id,
            "DeviceId":session.external_id,
            "DeviceName":session.device_name,
            "Client":auth.client,
            "ApplicationVersion":auth.version,
            "IsActive":true,
            "HasCustomDeviceName":false,
            "LastActivityDate":current.last_activity_date,
            "PlayState":{"CanSeek":false,"IsPaused":false,"IsMuted":false,
                "RepeatMode":"RepeatNone","PlaybackOrder":"Default"},
            "AdditionalUsers":[],"NowPlayingQueue":[],
            "PlayableMediaTypes":[],"SupportedCommands":[],
            "SupportsMediaControl":false,"SupportsRemoteControl":false,
            "Capabilities":{"PlayableMediaTypes":[],"SupportedCommands":[],
                "SupportsMediaControl":false,"SupportsPersistentIdentifier":true},
        },
        "ServerId":current.server_id,
        "AccessToken":login.token,
    })))
}

pub async fn current(pool: &PgPool, headers: &HeaderMap) -> ApiResult<Session> {
    let auth = authorization::parse(headers)?;
    let token = auth.token.ok_or(StatusCode::UNAUTHORIZED)?;
    sessions::resolve(pool, &token, auth.device_id.as_deref())
        .await
        .map_err(session_status)
}

pub async fn profile(State(pool): State<PgPool>, headers: HeaderMap) -> ApiResult<Json<User>> {
    let session = current(&pool, &headers).await?;
    Ok(Json(user(&pool, &session).await?))
}

pub async fn logout(State(pool): State<PgPool>, headers: HeaderMap) -> ApiResult<StatusCode> {
    let auth = authorization::parse(&headers)?;
    let token = auth.token.ok_or(StatusCode::UNAUTHORIZED)?;
    sessions::logout(&pool, &token, auth.device_id.as_deref())
        .await
        .map_err(session_status)?;
    Ok(StatusCode::NO_CONTENT)
}
