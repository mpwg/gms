// SPDX-License-Identifier: AGPL-3.0-or-later

//! API key management is restricted to interactive administrator sessions.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{
        Path, Query, State,
        rejection::{PathRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::map_response,
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use gms_store::{
    accounts::Role,
    api_keys::{self, Error, MasterKey},
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{ApiResult, sessions, validation};

type OperatorKey = Option<Extension<Arc<MasterKey>>>;

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Auth/Keys", get(list).post(create))
        .route("/Auth/Keys/{key}", delete(revoke))
        .route_layer(map_response(no_store))
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn admin(
    pool: &PgPool,
    headers: &HeaderMap,
    key: OperatorKey,
) -> ApiResult<(Uuid, Arc<MasterKey>)> {
    let session = sessions::current(pool, headers).await?;
    if session.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    let Extension(master) = key.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    Ok((session.user_id, master))
}

fn status(error: Error) -> StatusCode {
    match error {
        Error::Forbidden => StatusCode::FORBIDDEN,
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct KeyInfo<'a> {
    id: i64,
    app_name: &'a str,
    access_token: &'a str,
    app_version: &'static str,
    device_id: &'static str,
    device_name: &'static str,
    user_id: &'static str,
    date_created: &'a str,
    date_last_activity: &'a str,
    is_active: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct KeyList<'a> {
    items: Vec<KeyInfo<'a>>,
    start_index: usize,
    total_record_count: usize,
}

async fn list(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    key: OperatorKey,
) -> ApiResult<Response> {
    let (actor, master) = admin(&pool, &headers, key).await?;
    let keys = api_keys::list(&pool, actor, &master)
        .await
        .map_err(status)?;
    // Serialize from borrowed credentials without a second owned token string.
    let items = keys
        .iter()
        .map(|key| KeyInfo {
            id: key.id,
            app_name: &key.app,
            access_token: &key.token,
            app_version: "",
            device_id: "",
            device_name: "",
            user_id: "00000000000000000000000000000000",
            date_created: &key.created,
            date_last_activity: &key.last_activity,
            is_active: false,
        })
        .collect();
    Ok(Json(KeyList {
        items,
        start_index: 0,
        total_record_count: keys.len(),
    })
    .into_response())
}

#[derive(Deserialize)]
struct Create {
    #[serde(alias = "App")]
    app: String,
}

async fn create(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    key: OperatorKey,
    query: Result<Query<Create>, QueryRejection>,
) -> ApiResult<Response> {
    let (actor, master) = admin(&pool, &headers, key).await?;
    let Ok(Query(request)) = query else {
        return Ok(validation::missing("app", false));
    };
    if request.app.trim().is_empty() {
        return Ok(validation::missing("app", false));
    }
    api_keys::create(&pool, actor, &master, &request.app)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn revoke(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    key: OperatorKey,
    path: Result<Path<String>, PathRejection>,
) -> ApiResult<StatusCode> {
    let (actor, _) = admin(&pool, &headers, key).await?;
    let Path(token) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    api_keys::revoke(&pool, actor, &token)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}
