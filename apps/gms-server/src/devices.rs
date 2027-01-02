// SPDX-License-Identifier: AGPL-3.0-or-later

//! Administrator management of Jellyfin client devices.

use crate::{ApiResult, account_status, admin, sessions, validation};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{RawQuery, State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    middleware::map_response,
    response::{IntoResponse, Response, Result as HttpResult},
    routing::get,
};
use gms_store::{
    accounts::{AccountError, Role},
    devices::{self, Device},
    sessions::Session,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;

pub(crate) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Devices", get(list).delete(remove))
        .route("/Devices/Info", get(info))
        .route("/Devices/Options", get(options).post(set_name))
        .route_layer(map_response(admin::no_store))
}

async fn administrator(pool: &PgPool, headers: &HeaderMap) -> ApiResult<Session> {
    let actor = sessions::current(pool, headers).await?;
    if actor.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(actor)
}

fn bad_request() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "type":"https://tools.ietf.org/html/rfc9110#section-15.5.1",
            "title":"Bad Request",
            "status":400,
        })),
    )
        .into_response()
}

fn problem(error: AccountError) -> Response {
    match error {
        AccountError::Invalid => bad_request(),
        AccountError::NotFound => validation::not_found(),
        other => account_status(other).into_response(),
    }
}

fn parameter(query: Option<String>, key: &str) -> HttpResult<Option<String>> {
    let mut values = url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
        .filter(|(k, _)| k.eq_ignore_ascii_case(key));
    let first = values.next().map(|(_, value)| value.into_owned());
    if values.next().is_some() {
        return Err(bad_request().into());
    }
    Ok(first.filter(|value| !value.trim().is_empty()))
}

fn target(query: Option<String>) -> HttpResult<String> {
    parameter(query, "id")?.ok_or_else(|| validation::missing("id", false).into())
}

fn describe(device: Device) -> Value {
    let mut info = json!({
        "Name":device.name,
        "Id":device.external_id,
        "LastUserName":device.username,
        "LastUserId":device.user_id.simple().to_string(),
        "AppName":device.app_name,
        "AppVersion":device.app_version,
        "DateLastActivity":device.last_activity,
        "Capabilities":sessions::initial_capabilities(),
    });
    if let Some(name) = device.custom_name {
        info["CustomName"] = name.into();
    }
    info
}

async fn list(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> HttpResult<Json<Value>> {
    let actor = administrator(&pool, &headers).await?;
    let user = parameter(query, "userId")?
        .map(|id| validation::path_id("userId", &id))
        .transpose()?;
    let devices = devices::list(&pool, &actor, user, None)
        .await
        .map_err(|error| {
            if matches!(error, AccountError::NotFound) {
                (
                    StatusCode::NOT_FOUND,
                    [(CONTENT_TYPE, "text/plain")],
                    "Error processing request.",
                )
                    .into_response()
            } else {
                problem(error)
            }
        })?;
    let items = devices.into_iter().map(describe).collect::<Vec<_>>();
    Ok(Json(
        json!({"Items":items,"StartIndex":0,"TotalRecordCount":items.len()}),
    ))
}

async fn info(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> HttpResult<Json<Value>> {
    let actor = administrator(&pool, &headers).await?;
    let id = target(query)?;
    let device = devices::list(&pool, &actor, None, Some(&id))
        .await
        .map_err(problem)?
        .pop()
        .ok_or_else(validation::not_found)?;
    Ok(Json(describe(device)))
}

async fn options(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> HttpResult<Json<Value>> {
    let actor = administrator(&pool, &headers).await?;
    let id = target(query)?;
    let saved = devices::options(&pool, &actor, &id)
        .await
        .map_err(problem)?;
    let mut options = json!({"Id":saved.id,"DeviceId":saved.external_id});
    if let Some(name) = saved.custom_name {
        options["CustomName"] = name.into();
    }
    Ok(Json(options))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Update {
    // Clients may post the complete read DTO. Only the external ID identifies a device.
    #[serde(rename = "Id", alias = "id")]
    _id: Option<i32>,
    #[serde(alias = "deviceId")]
    device_id: Option<String>,
    #[serde(alias = "customName")]
    custom_name: Option<String>,
}

async fn set_name(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<StatusCode> {
    let actor = administrator(&pool, &headers).await?;
    let id = target(query)?;
    let dto: Update = validation::object(&headers, body, "deviceOptions")?;
    if dto.device_id.as_deref().is_some_and(|target| target != id) {
        return Err(bad_request().into());
    }
    devices::set_name(&pool, &actor, &id, dto.custom_name.as_deref())
        .await
        .map_err(problem)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> HttpResult<StatusCode> {
    let actor = administrator(&pool, &headers).await?;
    let id = target(query)?;
    devices::remove(&pool, &actor, &id)
        .await
        .map_err(|error| match error {
            AccountError::NotFound => bad_request(),
            other => problem(other),
        })?;
    Ok(StatusCode::NO_CONTENT)
}
