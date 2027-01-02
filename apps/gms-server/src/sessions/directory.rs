// SPDX-License-Identifier: AGPL-3.0-or-later

//! Account and local provider discovery for Jellyfin clients.

use super::{LOCAL_PROVIDER, User, current, manage, session_status};
use crate::{ApiResult, admin, validation};
use axum::{
    Json, Router,
    extract::{Path, RawQuery, State, rejection::PathRejection},
    http::{HeaderMap, StatusCode},
    middleware::map_response,
    response::Result as HttpResult,
    routing::{get, post},
};
use gms_store::{accounts::Role, sessions};
use serde::Serialize;
use serde_json::Map;
use sqlx::PgPool;

pub(crate) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Users", get(list).post(manage::update))
        .route("/Users/{userId}", get(by_id).delete(manage::delete))
        .route("/Users/Configuration", post(manage::configuration))
        .route("/Users/Public", get(public))
        .route("/Auth/Providers", get(auth_providers))
        .route("/Auth/PasswordResetProviders", get(reset_providers))
        .route_layer(map_response(admin::no_store))
}

// Local accounts are always hidden from unauthenticated sign-in screens.
async fn public() -> Json<Vec<User>> {
    Json(Vec::new())
}

async fn by_id(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> HttpResult<Json<User>> {
    let actor = current(&pool, &headers).await?;
    let Path(value) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let target = validation::path_id("userId", &value)?;
    let mut users = sessions::directory(&pool, &actor, Some(target), None)
        .await
        .map_err(session_status)?;
    let profile = users
        .pop()
        .ok_or((StatusCode::NOT_FOUND, Json("User not found")))?;
    Ok(Json(User::from(profile)))
}

async fn list(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> HttpResult<Json<Vec<User>>> {
    let actor = current(&pool, &headers).await?;
    let query = url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes());
    let mut errors = Map::new();
    let mut filter = |field: &str| {
        let (_, value) = query
            .clone()
            .find(|(key, _)| key.eq_ignore_ascii_case(field))?;
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("true") {
            return Some(true);
        }
        if trimmed.eq_ignore_ascii_case("false") {
            return Some(false);
        }
        if !trimmed.is_empty() {
            errors.insert(field.to_owned(), validation::invalid_value(&value));
        }
        None
    };
    let hidden = filter("isHidden");
    let disabled = filter("isDisabled");
    if !errors.is_empty() {
        return Err(validation::invalid(errors.into()).into());
    }
    if hidden == Some(false) {
        return Ok(Json(Vec::new()));
    }
    let users = sessions::directory(&pool, &actor, None, disabled)
        .await
        .map_err(session_status)?;
    Ok(Json(users.into_iter().map(User::from).collect()))
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Provider {
    id: &'static str,
    name: &'static str,
}

async fn providers(
    pool: &PgPool,
    headers: &HeaderMap,
    name: &'static str,
) -> ApiResult<Json<[Provider; 1]>> {
    if current(pool, headers).await?.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Json([Provider {
        id: LOCAL_PROVIDER,
        name,
    }]))
}

async fn auth_providers(
    State(pool): State<PgPool>,
    headers: HeaderMap,
) -> ApiResult<Json<[Provider; 1]>> {
    providers(&pool, &headers, "Local password").await
}

async fn reset_providers(
    State(pool): State<PgPool>,
    headers: HeaderMap,
) -> ApiResult<Json<[Provider; 1]>> {
    providers(&pool, &headers, "Administrator reset").await
}
