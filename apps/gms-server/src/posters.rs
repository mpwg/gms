// SPDX-License-Identifier: AGPL-3.0-or-later

//! Access to artwork follows the item's current library grant.

mod edit;
mod render;
mod variant;

use std::collections::BTreeMap;
use variant::{Output, RENDERS, Variant};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State, rejection::PathRejection},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{Response, Result as HttpResult},
    routing::get,
};
use gms_store::artwork::{self, Kind};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{authorization, sessions, validation};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Items/{itemId}/Images", get(infos))
        .route("/Items/{itemId}/Images/{imageType}/{imageIndex}/{tag}/{format}/{maxWidth}/{maxHeight}/{percentPlayed}/{unplayedCount}",get(image))
        .route(
            "/Items/{itemId}/Images/{imageType}",
            get(image).post(edit::change).delete(edit::change),
        )
        .route(
            "/Items/{itemId}/Images/{imageType}/{imageIndex}",
            get(image).post(edit::change).delete(edit::change),
        )
}

async fn infos(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(item): Path<String>,
) -> HttpResult<Json<Vec<Value>>> {
    let session = sessions::current(&pool, &headers).await?;
    let item = validation::path_id("itemId", &item)?;
    let images = artwork::infos(&pool, session.user_id, item)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(
        images
            .into_iter()
            .map(|image| {
                let mut info = json!({
                    "ImageTag":image.tag.simple().to_string(),
                    "Width":image.width,
                    "Height":image.height,
                    "Size":image.size
                });
                match image.kind {
                    Kind::Primary => info["ImageType"] = json!("Primary"),
                    Kind::Backdrop => {
                        info["ImageType"] = json!("Backdrop");
                        info["ImageIndex"] = json!(0);
                    }
                }
                info
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImagePath {
    item_id: String,
    image_type: String,
    image_index: Option<String>,
    #[serde(flatten)]
    options: BTreeMap<String, String>,
}

fn invalid(field: &str, value: &str) -> Response {
    validation::invalid(json!({(field):validation::invalid_value(value)}))
}

fn integer(field: &str, raw: &str) -> HttpResult<i32> {
    Ok(raw.parse().map_err(|_| invalid(field, raw))?)
}

fn check_index(raw: &str) -> HttpResult<()> {
    if integer("imageIndex", raw)? != 0 {
        return Err(StatusCode::NOT_FOUND.into());
    }
    Ok(())
}

fn target(path: &ImagePath) -> HttpResult<(Uuid, Kind)> {
    let item = validation::path_id("itemId", &path.item_id)?;
    if let Some(index) = &path.image_index {
        check_index(index)?;
    }
    let kind = if path.image_type.eq_ignore_ascii_case("Primary") {
        Kind::Primary
    } else if path.image_type.eq_ignore_ascii_case("Backdrop") {
        Kind::Backdrop
    } else if [
        "Art",
        "Banner",
        "Logo",
        "Thumb",
        "Disc",
        "Box",
        "Screenshot",
        "Menu",
        "Chapter",
        "BoxRear",
        "Profile",
    ]
    .iter()
    .any(|name| name.eq_ignore_ascii_case(&path.image_type))
    {
        return Err(StatusCode::NOT_FOUND.into());
    } else {
        return Err(invalid("imageType", &path.image_type).into());
    };
    Ok((item, kind))
}

async fn image(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    path: Result<Path<ImagePath>, PathRejection>,
) -> HttpResult<Response> {
    let auth = authorization::media(&headers, &uri, authorization::Media::Image)?;
    let session = sessions::from_credentials(&pool, &auth).await?;
    let Path(path) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let (item, kind) = target(&path)?;
    let variant = Variant::parse(&path, &uri)?;
    let permit = if variant.original() {
        None
    } else {
        Some(
            RENDERS
                .acquire()
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        )
    };
    let poster = artwork::get(
        &pool,
        session.user_id,
        item,
        kind,
        method == Method::GET || permit.is_some(),
    )
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .ok_or(StatusCode::NOT_FOUND)?;
    let output = if let Some(permit) = permit {
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            variant.render(poster)
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??
    } else {
        Output::original(poster)
    };
    Response::builder()
        .header(header::CONTENT_TYPE, output.format.to_mime_type())
        .header(header::CONTENT_DISPOSITION, "attachment")
        .header(header::CONTENT_LENGTH, output.length)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(output.body))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into())
}
