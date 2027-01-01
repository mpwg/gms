// SPDX-License-Identifier: AGPL-3.0-or-later

//! Public reads and session-authorized updates for account images.

use axum::{
    Router,
    body::Body,
    extract::{Query, Request, State, rejection::QueryRejection},
    http::{Method, StatusCode, header},
    middleware::map_response,
    response::Response,
    routing::get,
};
use gms_store::{
    accounts::Role,
    posters::Format,
    user_images::{self, Error},
};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    ApiResult,
    admin::no_store,
    image_upload::{self, Transfer},
    sessions,
};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/UserImage", get(image).post(change).delete(change))
        .route_layer(map_response(no_store))
}

#[derive(Deserialize)]
struct Read {
    #[serde(rename = "userId", alias = "UserId")]
    user: Uuid,
    #[serde(alias = "Format")]
    format: Option<String>,
}

async fn image(
    State(pool): State<PgPool>,
    method: Method,
    query: Result<Query<Read>, QueryRejection>,
) -> ApiResult<Response> {
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let image = user_images::get(&pool, query.user, method == Method::GET)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let (mime, name) = match image.format {
        Format::Png => ("image/png", "png"),
        Format::Jpeg => ("image/jpeg", "jpg"),
    };
    if let Some(format) = query.format
        && !format.eq_ignore_ascii_case("original")
        && !format.eq_ignore_ascii_case(name)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, image.length)
        .header(header::ETAG, format!("\"{}\"", image.tag.simple()))
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(image.data.unwrap_or_default()))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    #[serde(rename = "userId", alias = "UserId")]
    user: Option<Uuid>,
}

fn status(error: Error) -> StatusCode {
    match error {
        Error::Unauthorized => StatusCode::UNAUTHORIZED,
        Error::Forbidden => StatusCode::FORBIDDEN,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::WrongFormat => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        Error::Database(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn change(
    State(pool): State<PgPool>,
    query: Result<Query<Change>, QueryRejection>,
    request: Request,
) -> ApiResult<StatusCode> {
    let session = sessions::current(&pool, request.headers()).await?;
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let user = query.user.unwrap_or(session.user_id);
    if user != session.user_id && session.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    if request.method() == Method::DELETE {
        user_images::delete(&pool, &session, user)
            .await
            .map_err(status)?;
    } else {
        let (format, data) = image_upload::read(request, Transfer::Base64).await?;
        user_images::save(&pool, &session, user, format, &data)
            .await
            .map_err(status)?;
    }
    Ok(StatusCode::NO_CONTENT)
}
