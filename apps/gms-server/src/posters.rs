// SPDX-License-Identifier: AGPL-3.0-or-later

//! Access to an item's original local poster follows its library grant.

use axum::{
    Router,
    body::Body,
    extract::{Path, State, rejection::PathRejection},
    http::{HeaderMap, Method, StatusCode, header},
    response::{Response, Result as HttpResult},
    routing::get,
};
use gms_store::posters::{self, Format};
use sqlx::PgPool;

use crate::{sessions, validation};

pub(super) fn routes() -> Router<PgPool> {
    Router::new().route("/Items/{itemId}/Images/{imageType}", get(primary))
}

async fn primary(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    method: Method,
    path: Result<Path<(String, String)>, PathRejection>,
) -> HttpResult<Response> {
    let session = sessions::current(&pool, &headers).await?;
    let Path((item, kind)) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let item = validation::path_id("itemId", &item)?;
    if !kind.eq_ignore_ascii_case("Primary") {
        return Err(StatusCode::NOT_FOUND.into());
    }
    let poster = posters::get(&pool, session.user_id, item, method == Method::GET)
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
