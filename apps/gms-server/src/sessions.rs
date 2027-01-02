// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{ApiResult, account_status, authorization, validation};
use axum::{
    Json,
    body::{Bytes, HttpBody},
    extract::{FromRequest, Request, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response, Result as HttpResult},
};
use gms_store::{
    accounts::{self, AccountError, Role},
    policy::SyncPlayAccess,
    sessions::{self, Device, Session, SessionError},
    startup,
    user_configuration::Configuration,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub(super) mod active;
mod capabilities;
mod command_input;
mod control;
pub(super) mod directory;
mod manage;
mod media_request;
pub(super) mod password;
mod socket;
pub(crate) use socket::Connections;

pub(super) const LOCAL_PROVIDER: &str = "Gms.Local";

// Account mutation routes default to the caller. Never select one of
// several conflicting target parameters for an administrative write.
fn target_user(query: Option<&str>, caller: Uuid) -> HttpResult<Uuid> {
    let mut target = None;
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        if key.eq_ignore_ascii_case("userId") {
            if target.is_some() {
                return Err(validation::invalid(json!({"userId":["Specify one user ID."]})).into());
            }
            target = Some(validation::path_id("userId", &value)?);
        }
    }
    Ok(target.unwrap_or(caller))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Credentials {
    #[serde(alias = "username")]
    username: String,
    #[serde(alias = "pw")]
    pw: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct NewUser {
    #[serde(alias = "name")]
    name: String,
    #[serde(alias = "password")]
    password: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct User {
    name: String,
    id: String,
    server_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_login_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_activity_date: Option<String>,
    configuration: Configuration,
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
    is_hidden: bool,
    enable_content_downloading: bool,
    enable_video_playback_transcoding: bool,
    sync_play_access: SyncPlayAccess,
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
    sessions::profile(pool, session)
        .await
        .map(User::from)
        .map_err(session_status)
}

impl From<sessions::Profile> for User {
    fn from(profile: sessions::Profile) -> Self {
        let mut dto = Self::new(
            profile.username,
            profile.user_id,
            profile.server_id,
            profile.role,
            &profile.libraries,
            profile.has_password,
        );
        dto.last_login_date = profile.last_login;
        dto.last_activity_date = profile.last_activity;
        dto.configuration = profile.configuration;
        dto.policy.is_disabled = !profile.enabled;
        dto.policy.enable_content_downloading = profile.enable_content_downloading;
        dto.policy.enable_video_playback_transcoding = profile.enable_video_playback_transcoding;
        dto.policy.sync_play_access = profile.sync_play_access;
        dto
    }
}

impl User {
    fn new(
        name: String,
        id: Uuid,
        server: Uuid,
        role: Role,
        libraries: &[Uuid],
        has_password: bool,
    ) -> Self {
        let admin = role == Role::Admin;
        Self {
            name,
            id: id.simple().to_string(),
            server_id: server.simple().to_string(),
            last_login_date: None,
            last_activity_date: None,
            configuration: Configuration::default(),
            has_password,
            has_configured_password: has_password,
            has_configured_easy_password: false,
            enable_auto_login: false,
            policy: Policy {
                is_administrator: admin,
                is_disabled: false,
                is_hidden: true,
                enable_content_downloading: true,
                enable_video_playback_transcoding: false,
                sync_play_access: SyncPlayAccess::CreateAndJoinGroups,
                enable_all_folders: admin,
                enabled_folders: libraries.iter().map(|id| id.simple().to_string()).collect(),
                enable_all_devices: true,
                authentication_provider_id: LOCAL_PROVIDER,
                password_reset_provider_id: LOCAL_PROVIDER,
            },
        }
    }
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
    let client = sessions::Client {
        device,
        app_name: auth.client.as_deref().unwrap_or_default(),
        app_version: auth.version.as_deref().unwrap_or_default(),
    };
    let login = sessions::authenticate(&pool, &dto.username, dto.pw, client)
        .await
        .map_err(session_status)?;
    login_response(&pool, &auth, login).await
}

pub(super) fn initial_capabilities() -> Value {
    json!({"PlayableMediaTypes":[],"SupportedCommands":[],
        "SupportsMediaControl":false,"SupportsPersistentIdentifier":true})
}

pub(super) async fn login_response(
    pool: &PgPool,
    auth: &authorization::Authorization,
    login: sessions::Login,
) -> ApiResult<Json<Value>> {
    let session = login.session;
    let current = user(pool, &session).await?;
    Ok(Json(json!({
        "User":current,
        "SessionInfo":{
            "Id":session.id.simple().to_string(),
            "UserId":current.id,
            "UserName":current.name,
            "ServerId":current.server_id,
            "DeviceId":session.external_id,
            "DeviceName":login.custom_device_name.as_ref().unwrap_or(&session.device_name),
            "Client":auth.client,
            "ApplicationVersion":auth.version,
            "IsActive":true,
            "HasCustomDeviceName":login.custom_device_name.is_some(),
            "LastActivityDate":current.last_activity_date,
            "PlayState":{"CanSeek":false,"IsPaused":false,"IsMuted":false,
                "RepeatMode":"RepeatNone","PlaybackOrder":"Default"},
            "AdditionalUsers":[],"NowPlayingQueue":[],
            "PlayableMediaTypes":[],"SupportedCommands":[],
            "SupportsMediaControl":false,"SupportsRemoteControl":false,
            "Capabilities":initial_capabilities(),
        },
        "ServerId":current.server_id,
        "AccessToken":login.token,
    })))
}

pub async fn current(pool: &PgPool, headers: &HeaderMap) -> ApiResult<Session> {
    let auth = authorization::parse(headers)?;
    from_credentials(pool, &auth).await
}

pub(super) async fn from_credentials(
    pool: &PgPool,
    auth: &authorization::Authorization,
) -> ApiResult<Session> {
    let token = auth.token.as_deref().ok_or(StatusCode::UNAUTHORIZED)?;
    sessions::resolve(pool, token, auth.device_id.as_deref())
        .await
        .map_err(session_status)
}

async fn new_user_request(request: Request) -> HttpResult<NewUser> {
    if request.body().is_end_stream() {
        return Err(validation::missing("request", true).into());
    }
    if !validation::is_json(request.headers()) {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE.into());
    }
    let bytes = Bytes::from_request(request, &())
        .await
        .map_err(|error| error.status())?;
    // Serde accepts an array for a struct, and parsing into Value first
    // would discard duplicate password fields. Require an object directly.
    if bytes.trim_ascii_start().starts_with(b"{")
        && let Ok(input) = serde_json::from_slice(&bytes)
    {
        return Ok(input);
    }
    Err(validation::invalid(json!({
        "$":["Expected a valid user object with a Name field."],
        "request":["The request field is required."],
    }))
    .into())
}

pub async fn create_user(State(pool): State<PgPool>, request: Request) -> HttpResult<Json<User>> {
    let actor = current(&pool, request.headers()).await?;
    if actor.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let input = new_user_request(request).await?;
    let name = input.name.trim();
    if name.is_empty() {
        return Err(validation::missing("Name", false).into());
    }
    let server = startup::settings(&pool).await.map_err(account_status)?.id;
    let has_password = input.password.is_some();
    let result = match input.password {
        Some(password) => accounts::create_user(&pool, actor.user_id, name, password).await,
        None => accounts::create_pending_user(&pool, actor.user_id, name).await,
    };
    let id = result.map_err(|error| match error {
        AccountError::Duplicate => (
            StatusCode::BAD_REQUEST,
            [(CONTENT_TYPE, "text/plain")],
            "Error processing request.",
        )
            .into_response(),
        AccountError::Invalid => validation::invalid(json!({"$":["Invalid user data."]})),
        other => account_status(other).into_response(),
    })?;
    Ok(Json(User::new(
        name.to_owned(),
        id,
        server,
        Role::User,
        &[],
        has_password,
    )))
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
