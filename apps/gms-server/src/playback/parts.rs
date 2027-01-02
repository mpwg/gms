// SPDX-License-Identifier: AGPL-3.0-or-later

//! Additional video files belong to a movie and play in explicit import order.

use super::{
    ApiResult, ceiling, container, database, describe_sources, exceeds_limit, media_source,
    source_rate, subtitles, tracks_for,
};
use crate::{browse::Catalog, validation};
use axum::{
    Json,
    extract::{Path, rejection::PathRejection},
    http::StatusCode,
    response::Result as HttpResult,
};
use gms_store::{
    browse, parts,
    sources::{self, Source},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::num::NonZeroU64;
use uuid::Uuid;

/// A continuation's public item ID is its source ID. Never let a query
/// select the opening file or another part by overriding MediaSourceId.
pub(super) async fn requested_sources(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    requested: Option<Uuid>,
    limit: Option<NonZeroU64>,
) -> ApiResult<(Uuid, Vec<Source>)> {
    let files = sources::primary(pool, actor, item, requested)
        .await
        .map_err(database)?;
    if !files.is_empty() {
        return Ok((item, files));
    }
    let part = requested.unwrap_or(item);
    let movie = parts::resolve(pool, actor, part)
        .await
        .map_err(database)?
        .filter(|&movie| item == movie || item == part)
        .ok_or(StatusCode::NOT_FOUND)?;
    let sequence = sequence(pool, actor, movie, limit).await?;
    let file = sequence
        .into_iter()
        .find(|f| f.id == part)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok((movie, vec![file]))
}

pub(crate) async fn get(
    catalog: Catalog,
    requested: Result<Path<String>, PathRejection>,
) -> HttpResult<Json<Value>> {
    let Path(raw) = requested.map_err(|_| StatusCode::BAD_REQUEST)?;
    let id = validation::path_id("itemId", &raw)?;
    let items = if let Some(entry) = browse::detail(&catalog.pool, catalog.actor, id)
        .await
        .map_err(database)?
    {
        present(&catalog, &entry).await?
    } else if parts::resolve(&catalog.pool, catalog.actor, id)
        .await
        .map_err(database)?
        .is_some()
    {
        Vec::new()
    } else {
        return Err(StatusCode::NOT_FOUND.into());
    };
    Ok(Json(
        json!({"Items":items, "TotalRecordCount":items.len(),"StartIndex":0}),
    ))
}

pub(crate) async fn details(catalog: &Catalog, id: Uuid) -> ApiResult<Option<Value>> {
    let Some(movie) = parts::resolve(&catalog.pool, catalog.actor, id)
        .await
        .map_err(database)?
    else {
        return Ok(None);
    };
    let entry = browse::detail(&catalog.pool, catalog.actor, movie)
        .await
        .map_err(database)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let wanted = id.simple().to_string();
    Ok(present(catalog, &entry)
        .await?
        .into_iter()
        .find(|part| part["Id"] == wanted))
}

/// Advertise only consecutive playable parts of the chosen first file.
/// A bitrate ceiling must yield the same prefix on both detail and list reads.
pub(super) async fn eligible(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    first: &Source,
    limit: Option<NonZeroU64>,
) -> ApiResult<Vec<Source>> {
    if !first.has_parts || exceeds_limit(source_rate(first), limit) {
        return Ok(Vec::new());
    }
    let mut files = sources::continuations(pool, actor, item, first.id)
        .await
        .map_err(database)?;
    if let Some(end) = files
        .iter()
        .position(|file| exceeds_limit(source_rate(file), limit))
    {
        files.truncate(end);
    }
    Ok(files)
}

async fn sequence(
    pool: &PgPool,
    actor: Uuid,
    movie: Uuid,
    limit: Option<NonZeroU64>,
) -> ApiResult<Vec<Source>> {
    let files = sources::primary(pool, actor, movie, None)
        .await
        .map_err(database)?;
    let Some(first) = files.first() else {
        return Ok(Vec::new());
    };
    eligible(pool, actor, movie, first, limit).await
}

async fn present(catalog: &Catalog, movie: &browse::Entry) -> ApiResult<Vec<Value>> {
    if movie.kind != "movie" {
        return Ok(Vec::new());
    }
    let pool = &catalog.pool;
    let actor = catalog.actor;
    let limit = ceiling(pool, actor, catalog.access, None, None).await?;
    let files = sequence(pool, actor, movie.id, limit).await?;
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let tracks = tracks_for(pool, actor, &files).await?;
    let mut items = Vec::with_capacity(files.len());
    for file in files {
        let Some(format) = container(&file.relative_path) else {
            break;
        };
        let rate = source_rate(&file);
        let streams = subtitles::available(pool, actor, movie.id, &file, &tracks).await?;
        let source = media_source(&file, format, rate, streams, true, true);
        let mut item = json!({
            "Id":file.id.simple().to_string(), "Name":file.name,
            "ServerId":catalog.server.simple().to_string(),
            "IsFolder":false, "Type":"Video","MediaType":"Video","VideoType":"VideoFile",
            "CanDownload":file.can_download,"LocationType":"FileSystem"
        });
        if let Some(year) = movie.production_year {
            item["ProductionYear"] = json!(year);
        }
        describe_sources(&mut item, vec![source]);
        items.push(item);
    }
    Ok(items)
}
