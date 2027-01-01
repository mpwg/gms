// SPDX-License-Identifier: AGPL-3.0-or-later

//! API key management is restricted to interactive administrator sessions.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{
        Path, Query, Request, State,
        rejection::{PathRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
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

use crate::{
    ApiResult,
    admin::{no_store, object},
    sessions, validation,
};

type OperatorKey = Option<Extension<Arc<MasterKey>>>;

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Auth/Keys", get(list).post(create))
        .route("/Auth/Keys/{key}", delete(revoke))
        .route(
            "/Admin/Keys/{id}/Libraries",
            get(libraries).put(set_libraries),
        )
        .route_layer(map_response(no_store))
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

type KeyId = Result<Path<i64>, PathRejection>;

fn key_id(path: KeyId) -> ApiResult<i64> {
    let Path(id) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    if id <= 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(id)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Libraries<Id> {
    library_ids: Vec<Id>,
}

async fn libraries(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    key: OperatorKey,
    path: KeyId,
) -> ApiResult<Json<Libraries<String>>> {
    admin(&pool, &headers, key).await?;
    let grants = api_keys::catalog_libraries(&pool, key_id(path)?)
        .await
        .map_err(status)?;
    Ok(Json(Libraries {
        library_ids: grants
            .into_iter()
            .map(|row| row.id.simple().to_string())
            .collect(),
    }))
}

async fn set_libraries(
    State(pool): State<PgPool>,
    key: OperatorKey,
    path: KeyId,
    request: Request,
) -> ApiResult<StatusCode> {
    let (actor, _) = admin(&pool, request.headers(), key).await?;
    let id = key_id(path)?;
    let selection: Libraries<Uuid> = object(request).await?;
    api_keys::set_catalog_libraries(&pool, actor, id, &selection.library_ids)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}
