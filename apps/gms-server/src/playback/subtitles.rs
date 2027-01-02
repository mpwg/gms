// SPDX-License-Identifier: AGPL-3.0-or-later

//! Discover tracks on demand and authorize each delivery independently.

mod playlist;
mod request;
mod search;
mod upload;
pub use search::SubtitleArchive;

use std::path::Path;

use axum::{
    Router,
    body::Body,
    extract::{Path as Route, RawQuery, State, rejection::PathRejection},
    http::{HeaderMap, Method, StatusCode, header},
    response::Response,
    routing::get,
};
use gms_files::subtitles::{self, Container, Format, Sidecar, attachments, webvtt};
use gms_store::sources::{self, Source, Stream};
use gms_store::subtitle_uploads;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{database, verified_open};
use crate::{ApiResult, sessions};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .merge(search::routes())
        .merge(upload::routes())
        .route(
            "/Videos/{item}/{source}/Attachments/{index}",
            get(attachment),
        )
        .route(
            "/Videos/{item}/{source}/Subtitles/{index}/{stream}",
            get(deliver),
        )
        .route(
            "/Videos/{item}/{source}/Subtitles/{index}/{ticks}/{stream}",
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

pub(super) struct TrackList {
    pub(super) streams: Vec<Value>,
    pub(super) attachments: Vec<Value>,
}

pub(super) async fn available(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    source: &Source,
    tracks: &[Stream],
) -> ApiResult<TrackList> {
    let tracks: Vec<_> = tracks.iter().filter(|t| t.file_id == source.id).collect();
    let check_layout = tracks.iter().any(|t| embedded(t).is_some());
    let file = source.clone();
    // An unreadable sidecar directory must not prevent Direct Play.
    let inspected = tokio::task::spawn_blocking(move || {
        let mut handle = verified_open(&file)?;
        let exports = container(&file)
            .filter(|_| check_layout)
            .and_then(|kind| kind.exportable(&mut handle).ok())
            .unwrap_or_default();
        let external = subtitles::list(Path::new(&file.root), Path::new(&file.relative_path))
            .unwrap_or_default();
        let fonts = if matches!(container(&file), Some(Container::Matroska)) {
            attachments::list(&mut handle).unwrap_or_default()
        } else {
            Vec::new()
        };
        Some((exports, external, fonts))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let include_uploads = source.has_subtitle_uploads && inspected.is_some();
    let (exports, external, fonts) = inspected.unwrap_or_default();
    // The attachment index starts after embedded streams. Sibling
    // subtitles have their own route and cannot renumber attachments.
    let attachments = fonts
        .into_iter()
        .map(|font| {
            json!({
                "Index":tracks.len()+font.ordinal,
                "CodecTag":"[0][0][0][0]",
                "FileName":font.file_name,
                "MimeType":font.mime_type
            })
        })
        .collect();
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
    if !external.is_empty() {
        let (names, tracks): (Vec<_>, Vec<_>) =
            external.into_iter().map(|s| (s.name, s.track)).unzip();
        let indices = sources::subtitle_indices(pool, actor, item, source.id, &names)
            .await
            .map_err(database)?;
        let mut rows: Vec<_> = indices.into_iter().zip(tracks).collect();
        rows.sort_unstable_by_key(|(index, _)| *index);
        streams.extend(
            rows.into_iter()
                .map(|(index, track)| stream(item, source.id, index, track)),
        );
    }
    if include_uploads {
        let rows = subtitle_uploads::list(pool, actor, item, source.id)
            .await
            .map_err(database)?;
        streams.extend(
            rows.into_iter()
                .map(|upload| stream(item, source.id, upload.index, upload.track)),
        );
    }
    Ok(TrackList {
        streams,
        attachments,
    })
}

#[derive(Deserialize)]
struct Subtitle {
    item: Uuid,
    source: Uuid,
    index: i32,
    stream: String,
    ticks: Option<String>,
}

enum Origin {
    Embedded(u64, Format),
    External(String, Format),
    Uploaded(Vec<u8>, Format),
}

impl Origin {
    async fn resolve(pool: &PgPool, actor: Uuid, target: &Subtitle) -> ApiResult<Self> {
        if target.index >= subtitle_uploads::FIRST_INDEX {
            let (upload, bytes) =
                subtitle_uploads::read(pool, actor, target.item, target.source, target.index)
                    .await
                    .map_err(database)?
                    .ok_or(StatusCode::NOT_FOUND)?;
            return Ok(Self::Uploaded(bytes, upload.track.format));
        }
        let index = usize::try_from(target.index).map_err(|_| StatusCode::NOT_FOUND)?;
        let tracks = sources::streams(pool, actor, &[target.source])
            .await
            .map_err(database)?;
        if let Some(track) = tracks.get(index) {
            let (number, format) = embedded(track).ok_or(StatusCode::NOT_FOUND)?;
            return Ok(Self::Embedded(number, format));
        }
        sources::subtitle_name(pool, actor, target.item, target.source, target.index)
            .await
            .map_err(database)?
            .and_then(|name| {
                let format = request::format(name.rsplit_once('.')?.1)?;
                Some(Self::External(name, format))
            })
            .ok_or(StatusCode::NOT_FOUND)
    }

    fn format(&self) -> Format {
        match self {
            Self::Embedded(_, f) | Self::External(_, f) | Self::Uploaded(_, f) => *f,
        }
    }

    fn read(self, file: &Source) -> Option<Vec<u8>> {
        let mut handle = verified_open(file)?;
        match self {
            Self::Uploaded(bytes, _) => Some(bytes),
            Self::Embedded(number, format) => {
                container(file)?.extract(&mut handle, number, format).ok()
            }
            Self::External(name, _) => {
                subtitles::read(Path::new(&file.root), Path::new(&file.relative_path), &name).ok()
            }
        }
    }
}

async fn source_file(pool: &PgPool, actor: Uuid, item: Uuid, source: Uuid) -> ApiResult<Source> {
    sources::available(pool, actor, item, Some(source))
        .await
        .map_err(database)?
        .into_iter()
        .next()
        .ok_or(StatusCode::NOT_FOUND)
}

#[derive(Deserialize)]
struct Attachment {
    item: Uuid,
    source: Uuid,
    index: usize,
}

async fn attachment(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    method: Method,
    route: Result<Route<Attachment>, PathRejection>,
) -> ApiResult<Response> {
    let actor = sessions::current(&pool, &headers).await?.user_id;
    let Route(target) = route.map_err(|_| StatusCode::BAD_REQUEST)?;
    let file = source_file(&pool, actor, target.item, target.source).await?;
    if !matches!(container(&file), Some(Container::Matroska)) {
        return Err(StatusCode::NOT_FOUND);
    }
    let count = sources::streams(&pool, actor, &[file.id])
        .await
        .map_err(database)?
        .len();
    let ordinal = target
        .index
        .checked_sub(count)
        .ok_or(StatusCode::NOT_FOUND)?;
    let (font, bytes) = tokio::task::spawn_blocking(move || {
        let mut handle = verified_open(&file)?;
        attachments::extract(&mut handle, ordinal).ok().flatten()
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .ok_or(StatusCode::NOT_FOUND)?;
    response(method, &font.mime_type, bytes)
}

async fn deliver(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    method: Method,
    route: Result<Route<Subtitle>, PathRejection>,
    RawQuery(query): RawQuery,
) -> axum::response::Result<Response> {
    let actor = sessions::current(&pool, &headers).await?.user_id;
    let Route(mut target) = route.map_err(|_| StatusCode::BAD_REQUEST)?;
    let query = query.as_deref().unwrap_or_default();
    if target.ticks.is_none() && target.stream.eq_ignore_ascii_case("subtitles.m3u8") {
        return playlist::get(&pool, actor, &target, query, method).await;
    }
    let output = request::stream(&mut target, query)?;
    let file = source_file(&pool, actor, target.item, target.source).await?;
    let origin = Origin::resolve(&pool, actor, &target).await?;
    let input = origin.format();
    let convert =
        output.format == Format::WebVtt && (input != Format::WebVtt || output.window.is_some());
    if input != output.format && (!convert || input == Format::Pgs) {
        return Err(StatusCode::NOT_FOUND.into());
    }
    let content_type = match output.format {
        Format::Srt => "application/x-subrip",
        Format::Ass => "text/x-ssa; charset=utf-8",
        Format::WebVtt if convert => "text/vtt",
        Format::WebVtt => "text/vtt; charset=utf-8",
        Format::Pgs => "application/octet-stream",
    };
    let bytes = tokio::task::spawn_blocking(move || {
        let data = origin.read(&file)?;
        if convert {
            webvtt::render(input, &data, output.window.unwrap_or_default()).ok()
        } else {
            Some(data)
        }
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .ok_or(StatusCode::NOT_FOUND)?;
    Ok(response(method, content_type, bytes)?)
}

fn response(method: Method, content_type: &str, bytes: Vec<u8>) -> ApiResult<Response> {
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
