// SPDX-License-Identifier: AGPL-3.0-or-later

//! Discover tracks on demand and authorize each delivery independently.

use std::path::Path;

use axum::{
    Router,
    body::Body,
    extract::{Path as Route, State, rejection::PathRejection},
    http::{HeaderMap, Method, StatusCode, header},
    response::Response,
    routing::get,
};
use gms_files::subtitles::{self, Container, Format, Sidecar};
use gms_store::sources::{self, Source, Stream};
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

pub(super) fn format(tag: &str) -> Option<Format> {
    match tag {
        "S_TEXT/UTF8" => Some(Format::Srt),
        "S_TEXT/ASS" => Some(Format::Ass),
        "S_TEXT/WEBVTT" | "wvtt" => Some(Format::WebVtt),
        "S_HDMV/PGS" => Some(Format::Pgs),
        _ => None,
    }
}

pub(super) fn codec(format: Format) -> &'static str {
    match format {
        Format::Srt => "subrip",
        Format::Ass => "ass",
        Format::WebVtt => "webvtt",
        Format::Pgs => "hdmv_pgs_subtitle",
    }
}

fn extension(format: Format) -> &'static str {
    match format {
        Format::Srt => "srt",
        Format::Ass => "ass",
        Format::WebVtt => "vtt",
        Format::Pgs => "sup",
    }
}

fn container(file: &Source) -> Option<Container> {
    match super::container(&file.relative_path)? {
        "mp4" => Some(Container::Mp4),
        "mkv" => Some(Container::Matroska),
        _ => None,
    }
}

fn embedded(track: &Stream) -> Option<(u64, Format)> {
    if track.kind != "subtitle" {
        return None;
    }
    Some((
        track.number.try_into().ok()?,
        format(track.codec.as_deref()?)?,
    ))
}

fn delivery(row: &mut Value, item: Uuid, source: Uuid, index: i32, format: Format) {
    let extension = extension(format);
    let url = format!(
        "/Videos/{}/{}/Subtitles/{index}/Stream.{extension}",
        item.simple(),
        source.simple()
    );
    row["IsTextSubtitleStream"] = json!(format != Format::Pgs);
    row["SupportsExternalStream"] = json!(true);
    row["DeliveryMethod"] = json!("External");
    row["DeliveryUrl"] = Value::String(url);
}

fn stream(item: Uuid, source: Uuid, index: i32, track: Sidecar) -> Value {
    let mut result = json!({
        "Index":index,"Type":"Subtitle","Codec":codec(track.format),
        "IsDefault":track.default,"IsForced":track.forced,
        "IsHearingImpaired":track.hearing_impaired,"IsExternal":true,
    });
    delivery(&mut result, item, source, index, track.format);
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
    tracks: &[Stream],
) -> ApiResult<Vec<Value>> {
    let tracks: Vec<_> = tracks.iter().filter(|t| t.file_id == source.id).collect();
    let check_layout = tracks.iter().any(|t| embedded(t).is_some());
    let file = source.clone();
    // An unreadable sidecar directory must not prevent Direct Play.
    let (exports, external) = tokio::task::spawn_blocking(move || {
        let mut handle = verified_open(&file)?;
        let exports = container(&file)
            .filter(|_| check_layout)
            .and_then(|kind| kind.exportable(&mut handle).ok())
            .unwrap_or_default();
        let external = subtitles::list(Path::new(&file.root), Path::new(&file.relative_path))
            .unwrap_or_default();
        Some((exports, external))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .unwrap_or_default();
    let mut streams = Vec::with_capacity(tracks.len() + external.len());
    for (index, track) in tracks.into_iter().enumerate() {
        let mut row = super::media_stream(track, index);
        if let Some((_, format)) = embedded(track).filter(|pair| exports.contains(pair)) {
            delivery(
                &mut row,
                item,
                source.id,
                index
                    .try_into()
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
                format,
            );
        }
        streams.push(row);
    }
    if external.is_empty() {
        return Ok(streams);
    }
    let (names, tracks): (Vec<_>, Vec<_>) = external.into_iter().map(|s| (s.name, s.track)).unzip();
    let indices = sources::subtitle_indices(pool, actor, item, source.id, &names)
        .await
        .map_err(database)?;
    let mut rows: Vec<_> = indices.into_iter().zip(tracks).collect();
    rows.sort_unstable_by_key(|(index, _)| *index);
    streams.extend(
        rows.into_iter()
            .map(|(index, track)| stream(item, source.id, index, track)),
    );
    Ok(streams)
}

#[derive(Deserialize)]
struct Subtitle {
    item: Uuid,
    source: Uuid,
    index: i32,
    stream: String,
}

enum Origin {
    Embedded(u64, Format),
    External(String),
}

impl Origin {
    async fn resolve(pool: &PgPool, actor: Uuid, target: &Subtitle, ext: &str) -> ApiResult<Self> {
        let index = usize::try_from(target.index).map_err(|_| StatusCode::NOT_FOUND)?;
        let tracks = sources::streams(pool, actor, &[target.source])
            .await
            .map_err(database)?;
        if let Some(track) = tracks.get(index) {
            let (number, format) = embedded(track)
                .filter(|(_, format)| extension(*format) == ext)
                .ok_or(StatusCode::NOT_FOUND)?;
            return Ok(Self::Embedded(number, format));
        }
        sources::subtitle_name(pool, actor, target.item, target.source, target.index)
            .await
            .map_err(database)?
            .filter(|name| {
                name.rsplit_once('.')
                    .is_some_and(|(_, part)| part.eq_ignore_ascii_case(ext))
            })
            .map(Self::External)
            .ok_or(StatusCode::NOT_FOUND)
    }

    fn read(self, file: &Source) -> Option<Vec<u8>> {
        let mut handle = verified_open(file)?;
        match self {
            Self::Embedded(number, format) => {
                container(file)?.extract(&mut handle, number, format).ok()
            }
            Self::External(name) => {
                subtitles::read(Path::new(&file.root), Path::new(&file.relative_path), &name).ok()
            }
        }
    }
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
    let extension = target
        .stream
        .strip_prefix("Stream.")
        .ok_or(StatusCode::NOT_FOUND)?;
    let content_type = match extension {
        "srt" => "application/x-subrip",
        "ass" => "text/x-ssa; charset=utf-8",
        "vtt" => "text/vtt; charset=utf-8",
        "sup" => "application/octet-stream",
        _ => return Err(StatusCode::NOT_FOUND),
    };
    let origin = Origin::resolve(&pool, session.user_id, &target, extension).await?;
    let bytes = tokio::task::spawn_blocking(move || origin.read(&file))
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
