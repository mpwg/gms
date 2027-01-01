// SPDX-License-Identifier: AGPL-3.0-or-later

//! Administrative access to per-account streaming limits.

use axum::{
    Json, Router,
    extract::{Path, Request, State, rejection::PathRejection},
    http::StatusCode,
    middleware::map_response,
    routing::get,
};
use gms_store::{
    accounts::Role,
    limits::{self, Error, Limits},
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    ApiResult,
    admin::{Admin, no_store, object},
    sessions,
};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route(
            "/Admin/Users/{userId}/StreamingLimits",
            get(read).put(replace),
        )
        .route_layer(map_response(no_store))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct StreamingLimits {
    // An explicit null clears the limit. Omission must not do so.
    #[serde(deserialize_with = "Option::deserialize")]
    max_streams: Option<i32>,
    #[serde(deserialize_with = "Option::deserialize")]
    remote_bitrate: Option<i64>,
}

type Target = Result<Path<Uuid>, PathRejection>;

async fn read(
    Admin(_): Admin,
    State(pool): State<PgPool>,
    path: Target,
) -> ApiResult<Json<StreamingLimits>> {
    let Path(user) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let limits = limits::get(&pool, user)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(StreamingLimits {
        max_streams: limits.max_streams,
        remote_bitrate: limits.remote_bitrate,
    }))
}

async fn replace(
    State(pool): State<PgPool>,
    path: Target,
    request: Request,
) -> ApiResult<StatusCode> {
    // Keep the session identity so the store can check for a concurrent logout.
    let session = sessions::current(&pool, request.headers()).await?;
    if session.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    let Path(user) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let input: StreamingLimits = object(request).await?;
    let limits = Limits {
        max_streams: input.max_streams,
        remote_bitrate: input.remote_bitrate,
    };
    limits::set(&pool, &session, user, limits)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn status(error: Error) -> StatusCode {
    match error {
        Error::Unauthorized => StatusCode::UNAUTHORIZED,
        Error::Forbidden => StatusCode::FORBIDDEN,
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::Database(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}
