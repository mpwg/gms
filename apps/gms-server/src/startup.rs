// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{ApiResult, account_status};
use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use gms_store::{
    accounts,
    startup::{self, Changes, Settings},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

type Input<T> = Result<Json<T>, JsonRejection>;

pub async fn public(State(pool): State<PgPool>) -> ApiResult<Json<Value>> {
    let settings = startup::settings(&pool).await.map_err(account_status)?;
    Ok(Json(json!({
        "ServerName":settings.server_name,
        "Version":"12.4.0",
        "ProductName":"Géhri Media Server",
        "Id":settings.id.simple().to_string(),
        "StartupWizardCompleted":settings.wizard_finished
    })))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Configuration {
    server_name: Option<String>,
    #[serde(rename = "UICulture")]
    ui_culture: Option<String>,
    metadata_country_code: Option<String>,
    preferred_metadata_language: Option<String>,
}

async fn unclaimed(pool: &PgPool) -> ApiResult<Settings> {
    let settings = startup::settings(pool).await.map_err(account_status)?;
    if settings.configured {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(settings)
}

pub async fn configuration(State(pool): State<PgPool>) -> ApiResult<Json<Configuration>> {
    let settings = unclaimed(&pool).await?;
    Ok(Json(Configuration {
        server_name: Some(settings.server_name),
        ui_culture: Some(settings.ui_culture),
        metadata_country_code: Some(settings.metadata_country),
        preferred_metadata_language: Some(settings.metadata_language),
    }))
}

pub async fn configure(
    State(pool): State<PgPool>,
    input: Input<Configuration>,
) -> ApiResult<StatusCode> {
    unclaimed(&pool).await?;
    let Json(dto) = input.map_err(|_| StatusCode::BAD_REQUEST)?;
    startup::configure(
        &pool,
        None,
        Changes {
            server_name: dto.server_name,
            ui_culture: dto.ui_culture,
            metadata_country: dto.metadata_country_code,
            metadata_language: dto.preferred_metadata_language,
        },
    )
    .await
    .map_err(account_status)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn first_user(State(pool): State<PgPool>) -> ApiResult<Json<Value>> {
    unclaimed(&pool).await?;
    Ok(Json(json!({"Name":""})))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct FirstUser {
    name: String,
    password: String,
}

pub async fn setup(State(pool): State<PgPool>, input: Input<FirstUser>) -> ApiResult<StatusCode> {
    let Json(dto) = input.map_err(|_| StatusCode::BAD_REQUEST)?;
    accounts::setup_admin(&pool, &dto.name, dto.password)
        .await
        .map_err(account_status)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Remote {
    enable_remote_access: bool,
}

pub async fn remote(State(pool): State<PgPool>, input: Input<Remote>) -> ApiResult<StatusCode> {
    unclaimed(&pool).await?;
    let Json(dto) = input.map_err(|_| StatusCode::BAD_REQUEST)?;
    startup::remote_access(&pool, None, dto.enable_remote_access)
        .await
        .map_err(account_status)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn complete(State(pool): State<PgPool>) -> ApiResult<StatusCode> {
    startup::finish(&pool, None).await.map_err(|e| match e {
        accounts::AccountError::Forbidden => StatusCode::UNAUTHORIZED,
        other => account_status(other),
    })?;
    Ok(StatusCode::NO_CONTENT)
}
