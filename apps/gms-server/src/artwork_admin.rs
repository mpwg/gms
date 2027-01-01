// SPDX-License-Identifier: AGPL-3.0-or-later

//! GMS administrative artwork policy and manual image selection.

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Request, State, rejection::PathRejection},
    http::StatusCode,
    middleware::map_response,
    routing::{get, post},
};
use gms_store::artwork::{self, Error, Kind, Provider};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    ApiResult,
    admin::{Admin, no_store, object},
    image_upload::{self, Transfer},
};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route(
            "/Admin/Libraries/{libraryId}/ArtworkPolicy",
            post(configure),
        )
        .route(
            "/Admin/Items/{itemId}/Artwork/{imageType}",
            get(selected).post(upload),
        )
        .route(
            "/Admin/Items/{itemId}/Artwork/{imageType}/Unlock",
            post(unlock),
        )
        .route_layer(map_response(no_store))
}

pub(super) fn status(error: Error) -> StatusCode {
    match error {
        Error::Forbidden => StatusCode::FORBIDDEN,
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::Database => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Policy {
    providers: Vec<String>,
}

async fn configure(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    path: Result<Path<Uuid>, PathRejection>,
    request: Request,
) -> ApiResult<StatusCode> {
    let Path(library) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let policy: Policy = object(request).await?;
    let providers = policy
        .providers
        .iter()
        .map(|name| match name.as_str() {
            "tmdb" => Ok(Provider::Tmdb),
            "tvdb" => Ok(Provider::Tvdb),
            "fanart" => Ok(Provider::Fanart),
            _ => Err(StatusCode::BAD_REQUEST),
        })
        .collect::<ApiResult<Vec<_>>>()?;
    artwork::configure(&pool, actor, library, &providers)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}

type Target = Result<Path<(Uuid, String)>, PathRejection>;

fn target(path: Target) -> ApiResult<(Uuid, Kind)> {
    let Path((item, name)) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let kind = if name.eq_ignore_ascii_case("Primary") {
        Kind::Primary
    } else if name.eq_ignore_ascii_case("Backdrop") {
        Kind::Backdrop
    } else {
        return Err(StatusCode::BAD_REQUEST);
    };
    Ok((item, kind))
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Selection {
    tag: String,
    source: String,
    asset: Option<String>,
    updated_at: String,
    locked: bool,
}

async fn selected(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    path: Target,
) -> ApiResult<Json<Selection>> {
    let (item, kind) = target(path)?;
    let image = artwork::get(&pool, actor, item, kind, false)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(Selection {
        tag: image.tag.simple().to_string(),
        locked: image.source == "manual",
        source: image.source,
        asset: image.asset,
        updated_at: image.updated_at,
    }))
}

async fn upload(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    path: Target,
    request: Request,
) -> ApiResult<StatusCode> {
    let (item, kind) = target(path)?;
    let data = image_upload::artwork(request, Transfer::Raw).await?;
    artwork::select(&pool, actor, item, kind, &data)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn unlock(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    path: Target,
    request: Request,
) -> ApiResult<StatusCode> {
    let (item, kind) = target(path)?;
    to_bytes(request.into_body(), 0)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    artwork::unlock(&pool, actor, item, kind)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}
