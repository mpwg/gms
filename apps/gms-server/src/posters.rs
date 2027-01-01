// SPDX-License-Identifier: AGPL-3.0-or-later

//! Access to original artwork follows the item's current library grant.

use axum::{
    Router,
    body::Body,
    extract::{Path, State, rejection::PathRejection},
    http::{HeaderMap, Method, StatusCode, header},
    response::{Response, Result as HttpResult},
    routing::get,
};
use gms_store::{
    artwork::{self, Kind},
    posters::Format,
};
use serde::Deserialize;
use sqlx::PgPool;

use crate::{sessions, validation};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Items/{itemId}/Images/{imageType}", get(image))
        .route(
            "/Items/{itemId}/Images/{imageType}/{imageIndex}",
            get(image),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImagePath {
    item_id: String,
    image_type: String,
    image_index: Option<String>,
}

async fn image(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    method: Method,
    path: Result<Path<ImagePath>, PathRejection>,
) -> HttpResult<Response> {
    let session = sessions::current(&pool, &headers).await?;
    let Path(path) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let item = validation::path_id("itemId", &path.item_id)?;
    if path
        .image_index
        .as_deref()
        .is_some_and(|index| index != "0")
    {
        return Err(StatusCode::NOT_FOUND.into());
    }
    let kind = if path.image_type.eq_ignore_ascii_case("Primary") {
        Kind::Primary
    } else if path.image_type.eq_ignore_ascii_case("Backdrop") {
        Kind::Backdrop
    } else {
        return Err(StatusCode::NOT_FOUND.into());
    };
    let poster = artwork::get(&pool, session.user_id, item, kind, method == Method::GET)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let mime = match poster.format {
        Format::Png => "image/png",
        Format::Jpeg => "image/jpeg",
    };
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, poster.length)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(poster.data.unwrap_or_default()))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into())
}
