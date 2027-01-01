// SPDX-License-Identifier: AGPL-3.0-or-later

use std::{net::SocketAddr, sync::Arc};

use crate::{ApiResult, account_status, authorization, sessions, validation};
use axum::{
    Extension, Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::Result as HttpResult,
};
use gms_store::{
    accounts,
    api_keys::{self, MasterKey},
    startup::{self, Changes, Settings},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

type Input<T> = Result<Json<T>, JsonRejection>;

pub async fn info(
    State(pool): State<PgPool>,
    master: Option<Extension<Arc<MasterKey>>>,
    listener: Option<Extension<SocketAddr>>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    authenticate_system_request(&pool, master, &headers).await?;
    public(State(pool), listener).await
}

pub async fn public(
    State(pool): State<PgPool>,
    listener: Option<Extension<SocketAddr>>,
) -> ApiResult<Json<Value>> {
    let settings = startup::settings(&pool).await.map_err(account_status)?;
    let mut info = json!({
        "ServerName":settings.server_name,
        "Version":"12.4.0",
        "ProductName":"Géhri Media Server",
        "OperatingSystem":"",
        "Id":settings.id.simple().to_string(),
        "StartupWizardCompleted":settings.wizard_finished
    });
    // A wildcard bind has no single advertised address. Never derive a server
    // URL from the client's Host or forwarding headers.
    if let Some(Extension(address)) = listener
        && !address.ip().is_unspecified()
    {
        info["LocalAddress"] = json!(format!("http://{address}"));
    }
    Ok(Json(info))
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Configuration {
    #[serde(deserialize_with = "server_name")]
    server_name: String,
    #[serde(rename = "UICulture")]
    ui_culture: String,
    metadata_country_code: String,
    preferred_metadata_language: String,
}

impl From<Settings> for Configuration {
    fn from(settings: Settings) -> Self {
        Self {
            server_name: settings.server_name,
            ui_culture: settings.ui_culture,
            metadata_country_code: settings.metadata_country,
            preferred_metadata_language: settings.metadata_language,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct SystemConfiguration {
    #[serde(flatten)]
    configuration: Configuration,
    is_startup_wizard_completed: bool,
    quick_connect_available: bool,
}

async fn authenticate_system_request(
    pool: &PgPool,
    master: Option<Extension<Arc<MasterKey>>>,
    headers: &HeaderMap,
) -> ApiResult<()> {
    let auth = authorization::integration(headers)?;
    let token = auth.token.as_deref().ok_or(StatusCode::UNAUTHORIZED)?;
    let application = match master {
        Some(Extension(master)) => api_keys::authenticate(pool, &master, token)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        None => false,
    };
    if !application {
        sessions::from_credentials(pool, &auth).await?;
    }
    Ok(())
}

pub async fn system_configuration(
    State(pool): State<PgPool>,
    master: Option<Extension<Arc<MasterKey>>>,
    headers: HeaderMap,
) -> ApiResult<Json<SystemConfiguration>> {
    authenticate_system_request(&pool, master, &headers).await?;
    let settings = startup::settings(&pool).await.map_err(account_status)?;
    Ok(Json(SystemConfiguration {
        is_startup_wizard_completed: settings.wizard_finished,
        configuration: settings.into(),
        quick_connect_available: true,
    }))
}

// The legacy setup endpoint accepts numeric names and returns them as strings.
fn server_name<'de, D: serde::Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    match Value::deserialize(input)? {
        Value::String(name) => Ok(name),
        Value::Number(number) => Ok(number.to_string()),
        Value::Null => Ok(String::new()),
        _ => Err(serde::de::Error::custom("invalid server name")),
    }
}

async fn access(pool: &PgPool, headers: &HeaderMap) -> ApiResult<(Settings, Option<Uuid>)> {
    let settings = startup::settings(pool).await.map_err(account_status)?;
    if !settings.configured {
        return Ok((settings, None));
    }
    let actor = sessions::current(pool, headers).await?.user_id;
    accounts::require_admin(pool, actor)
        .await
        .map_err(account_status)?;
    Ok((settings, Some(actor)))
}

pub async fn configuration(
    State(pool): State<PgPool>,
    headers: HeaderMap,
) -> ApiResult<Json<Configuration>> {
    let (settings, _) = access(&pool, &headers).await?;
    Ok(Json(settings.into()))
}

fn required<T>(input: Input<T>, field: &str) -> HttpResult<T> {
    match input {
        Ok(Json(value)) => Ok(value),
        Err(_) => Err(validation::missing(field, true).into()),
    }
}

pub async fn configure(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    input: Input<Configuration>,
) -> HttpResult<StatusCode> {
    let (_, actor) = access(&pool, &headers).await?;
    let dto = required(input, "startupConfiguration")?;
    startup::configure(
        &pool,
        actor,
        Changes {
            server_name: Some(dto.server_name),
            ui_culture: Some(dto.ui_culture),
            metadata_country: Some(dto.metadata_country_code),
            metadata_language: Some(dto.preferred_metadata_language),
        },
    )
    .await
    .map_err(account_status)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn first_user(State(pool): State<PgPool>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let (settings, _) = access(&pool, &headers).await?;
    Ok(Json(
        json!({"Name":settings.owner_name.unwrap_or_default()}),
    ))
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase")]
pub struct FirstUser {
    name: String,
    password: String,
}

pub async fn setup(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    input: Input<FirstUser>,
) -> HttpResult<StatusCode> {
    let (_, actor) = access(&pool, &headers).await?;
    if actor.is_some() {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let dto = required(input, "startupUserDto")?;
    if dto.password.is_empty() {
        return Err((StatusCode::BAD_REQUEST, Json("Password must not be empty")).into());
    }
    accounts::setup_admin(&pool, &dto.name, dto.password)
        .await
        .map_err(account_status)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Remote {
    #[serde(default)]
    enable_remote_access: bool,
}

pub async fn remote(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    input: Input<Remote>,
) -> HttpResult<StatusCode> {
    let (_, actor) = access(&pool, &headers).await?;
    let dto = required(input, "startupRemoteAccessDto")?;
    startup::remote_access(&pool, actor, dto.enable_remote_access)
        .await
        .map_err(account_status)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn complete(State(pool): State<PgPool>, headers: HeaderMap) -> ApiResult<StatusCode> {
    let actor = if startup::settings(&pool)
        .await
        .map_err(account_status)?
        .wizard_finished
    {
        Some(sessions::current(&pool, &headers).await?.user_id)
    } else {
        None
    };
    startup::finish(&pool, actor).await.map_err(|e| match e {
        accounts::AccountError::Forbidden if actor.is_some() => StatusCode::FORBIDDEN,
        accounts::AccountError::Forbidden => StatusCode::UNAUTHORIZED,
        other => account_status(other),
    })?;
    Ok(StatusCode::NO_CONTENT)
}
