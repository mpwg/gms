// SPDX-License-Identifier: AGPL-3.0-or-later

//! Session-authenticated fallback fonts for subtitle renderers.

use std::{
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{Path as Route, State, rejection::PathRejection},
    http::{HeaderMap, StatusCode, header},
    middleware::map_response,
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Datelike, SecondsFormat, TimeDelta, Utc};
use serde::Serialize;
use sqlx::PgPool;

use crate::{ApiResult, admin, sessions};

/// Immutable startup snapshot. No client-supplied path reaches the filesystem.
#[derive(Clone, Default)]
pub struct FallbackFonts(Arc<[FontFile]>);

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct FontFile {
    name: String,
    size: usize,
    date_created: String,
    date_modified: String,
    #[serde(skip)]
    mime: &'static str,
    #[serde(skip)]
    bytes: Bytes,
}

fn timestamp(time: SystemTime) -> Result<String, &'static str> {
    const INVALID: &str = "GMS_FALLBACK_FONT_DIR contains an invalid timestamp";
    let epoch = DateTime::<Utc>::UNIX_EPOCH;
    let date = match time.duration_since(UNIX_EPOCH) {
        Ok(d) => epoch.checked_add_signed(TimeDelta::from_std(d).map_err(|_| INVALID)?),
        Err(e) => epoch.checked_sub_signed(TimeDelta::from_std(e.duration()).map_err(|_| INVALID)?),
    }
    .filter(|date| (1..=9999).contains(&date.year()))
    .ok_or(INVALID)?;
    Ok(date.to_rfc3339_opts(SecondsFormat::Micros, true))
}

impl FallbackFonts {
    /// Load the administrator's configured directory once before serving requests.
    pub fn load(root: &Path) -> Result<Self, &'static str> {
        let files =
            gms_files::fonts::load(root).map_err(|_| "could not load GMS_FALLBACK_FONT_DIR")?;
        let mut fonts = Vec::with_capacity(files.len());
        for file in files {
            fonts.push(FontFile {
                name: file.name,
                size: file.bytes.len(),
                date_created: timestamp(file.created)?,
                date_modified: timestamp(file.modified)?,
                mime: file.mime,
                bytes: file.bytes.into(),
            });
        }
        Ok(Self(fonts.into()))
    }
}

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/FallbackFont/Fonts", get(list))
        .route("/FallbackFont/Fonts/{name}", get(download))
        .layer(map_response(admin::no_store))
}

async fn list(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    fonts: Option<Extension<FallbackFonts>>,
) -> ApiResult<Response> {
    sessions::current(&pool, &headers).await?;
    let fonts = fonts.map(|Extension(f)| f).unwrap_or_default();
    Ok(Json(fonts.0.as_ref()).into_response())
}

async fn download(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    fonts: Option<Extension<FallbackFonts>>,
    route: Result<Route<String>, PathRejection>,
) -> ApiResult<Response> {
    sessions::current(&pool, &headers).await?;
    let Route(name) = route.map_err(|_| StatusCode::NOT_FOUND)?;
    let Extension(fonts) = fonts.ok_or(StatusCode::NOT_FOUND)?;
    let font = fonts
        .0
        .iter()
        .find(|font| font.name == name)
        .ok_or(StatusCode::NOT_FOUND)?;
    Response::builder()
        .header(header::CONTENT_TYPE, font.mime)
        .header(header::CONTENT_LENGTH, font.size)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(font.bytes.clone()))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}
