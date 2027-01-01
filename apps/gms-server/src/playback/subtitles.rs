// SPDX-License-Identifier: AGPL-3.0-or-later

//! Discover external tracks on demand and serve only the current original.

use std::path::Path;

use axum::{
    Router,
    body::Body,
    extract::{Path as Route, State, rejection::PathRejection},
    http::{HeaderMap, Method, StatusCode, header},
    response::Response,
    routing::get,
};
use gms_files::subtitles::{self, Format, Sidecar};
use gms_store::sources::{self, Source};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{database, verified_open};
use crate::{ApiResult, sessions};

pub(super) fn routes() -> Router<PgPool> {
    Router::new().route(
        "/Videos/{item}/{source}/Subtitles/{index}/{stream}",
        get(deliver),
    )
}

fn stream(item: Uuid, source: Uuid, index: i32, track: Sidecar) -> Value {
    let (codec, extension) = match track.format {
        Format::Srt => ("subrip", "srt"),
        Format::Ass => ("ass", "ass"),
        Format::WebVtt => ("webvtt", "vtt"),
        Format::Pgs => ("hdmv_pgs_subtitle", "sup"),
    };
    let url = format!(
        "/Videos/{}/{}/Subtitles/{index}/Stream.{extension}",
        item.simple(),
        source.simple()
    );
    let mut result = json!({
        "Index":index,"Type":"Subtitle","Codec":codec,
        "IsDefault":track.default,"IsForced":track.forced,
        "IsHearingImpaired":track.hearing_impaired,
        "IsTextSubtitleStream":track.format != Format::Pgs,
        "IsExternal":true,"SupportsExternalStream":true,
        "DeliveryMethod":"External","DeliveryUrl":url,
    });
    if let Some(language) = track.language {
        result["Language"] = json!(language);
    }
    result
}

pub(super) async fn available(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    source: &Source,
) -> ApiResult<Vec<Value>> {
    let file = source.clone();
    // An unreadable sidecar directory must not prevent Direct Play.
    let external = tokio::task::spawn_blocking(move || {
        verified_open(&file)?;
        subtitles::list(Path::new(&file.root), Path::new(&file.relative_path)).ok()
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .unwrap_or_default();
    if external.is_empty() {
        return Ok(Vec::new());
    }
    let (names, tracks): (Vec<_>, Vec<_>) = external.into_iter().map(|s| (s.name, s.track)).unzip();
    let indices = sources::subtitle_indices(pool, actor, item, source.id, &names)
        .await
        .map_err(database)?;
    let mut rows: Vec<_> = indices.into_iter().zip(tracks).collect();
    rows.sort_unstable_by_key(|(index, _)| *index);
    Ok(rows
        .into_iter()
        .map(|(index, track)| stream(item, source.id, index, track))
        .collect())
}

#[derive(Deserialize)]
struct Subtitle {
    item: Uuid,
    source: Uuid,
    index: i32,
    stream: String,
}

async fn deliver(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    method: Method,
    route: Result<Route<Subtitle>, PathRejection>,
) -> ApiResult<Response> {
    let session = sessions::current(&pool, &headers).await?;
    let Route(target) = route.map_err(|_| StatusCode::BAD_REQUEST)?;
    let file = sources::available(&pool, session.user_id, target.item, Some(target.source))
        .await
        .map_err(database)?
        .into_iter()
        .next()
        .ok_or(StatusCode::NOT_FOUND)?;
    let name = sources::subtitle_name(
        &pool,
        session.user_id,
        target.item,
        target.source,
        target.index,
    )
    .await
    .map_err(database)?
    .ok_or(StatusCode::NOT_FOUND)?;
    let extension = target
        .stream
        .strip_prefix("Stream.")
        .ok_or(StatusCode::NOT_FOUND)?;
    if !name
        .rsplit_once('.')
        .is_some_and(|(_, part)| part.eq_ignore_ascii_case(extension))
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let content_type = match extension {
        "srt" => "application/x-subrip",
        "ass" => "text/x-ssa; charset=utf-8",
        "vtt" => "text/vtt; charset=utf-8",
        "sup" => "application/octet-stream",
        _ => return Err(StatusCode::NOT_FOUND),
    };
    let bytes = tokio::task::spawn_blocking(move || {
        verified_open(&file)?;
        subtitles::read(Path::new(&file.root), Path::new(&file.relative_path), &name).ok()
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .ok_or(StatusCode::NOT_FOUND)?;
    Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, bytes.len())
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(bytes)
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}
