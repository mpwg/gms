// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin playback negotiation and delivery of the original stream.

use crate::{ApiResult, authorization, direct, sessions, validation};
use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, Query, rejection::JsonRejection},
    http::{HeaderMap, Method, StatusCode, request::Parts},
    response::{IntoResponse, Response},
    routing::get,
};
use gms_store::{
    limits, progress,
    sessions::Session,
    sources::{self, Source, Stream},
};
use gms_types::bitrate::{Access, Limits};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::num::NonZeroU64;
use std::{fs::File, os::unix::fs::MetadataExt, path::Path as FilePath, time::UNIX_EPOCH};
use uuid::Uuid;

mod admission;
mod fragments;
mod profile;
mod segments;
mod subtitles;

const MP4_CONTAINERS: &str = "mov,mp4,m4a,3gp,3g2,mj2";

pub fn routes() -> Router<PgPool> {
    Router::new()
        .merge(fragments::routes())
        .merge(subtitles::routes())
        .route(
            "/MediaSegments/{itemId}",
            get(segments::get).layer(axum::middleware::map_response(crate::browse::catalog_error)),
        )
        .route("/Items/{itemId}/PlaybackInfo", get(info).post(posted))
        .route("/Videos/{itemId}/{stream}", get(video).head(video))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Options {
    #[serde(alias = "MaxStreamingBitrate")]
    max_streaming_bitrate: Option<u32>,
    #[serde(alias = "PlaySessionId")]
    play_session_id: Option<Uuid>,
    #[serde(alias = "MediaSourceId")]
    media_source_id: Option<Uuid>,
    #[serde(alias = "UserId")]
    user_id: Option<Uuid>,
    #[serde(alias = "DeviceId")]
    device_id: Option<String>,
    #[serde(alias = "Container")]
    container: Option<String>,
    #[serde(alias = "EnableDirectPlay")]
    enable_direct_play: Option<bool>,
    #[serde(alias = "EnableDirectStream")]
    enable_direct_stream: Option<bool>,
    #[serde(alias = "DeviceProfile")]
    device_profile: Option<profile::DeviceProfile>,
    #[serde(alias = "AudioStreamIndex")]
    audio_stream_index: Option<i32>,
    #[serde(alias = "SubtitleStreamIndex")]
    subtitle_stream_index: Option<i32>,
    #[serde(alias = "MaxAudioChannels")]
    max_audio_channels: Option<u32>,
    #[serde(alias = "StartTimeTicks")]
    start_time_ticks: Option<u64>,
    #[serde(alias = "AllowVideoStreamCopy")]
    allow_video_stream_copy: Option<bool>,
    #[serde(alias = "AllowAudioStreamCopy")]
    allow_audio_stream_copy: Option<bool>,
}

impl Options {
    fn validate(&self, session: &Session) -> ApiResult<()> {
        if self.user_id.is_some_and(|id| id != session.user_id)
            || self
                .device_id
                .as_deref()
                .is_some_and(|id| id != session.external_id)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }
}

fn database(error: sqlx::Error) -> StatusCode {
    match error {
        sqlx::Error::RowNotFound => StatusCode::NOT_FOUND,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[derive(Deserialize)]
struct PlaybackPath {
    #[serde(rename = "itemId")]
    item_id: String,
    stream: Option<String>,
}

struct Target {
    hls: Option<crate::Hls>,
    access: Access,
    pool: PgPool,
    session: Session,
    item: Uuid,
    route: Option<String>,
    options: Options,
}

impl FromRequestParts<PgPool> for Target {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> Result<Self, Response> {
        let session = sessions::current(pool, &parts.headers)
            .await
            .map_err(IntoResponse::into_response)?;
        Target::extract(parts, pool, session).await
    }
}

// Only the video byte route accepts Plezy's URL credentials. PlaybackInfo
// and the worker endpoints keep their header-only session checks.
struct DirectTarget(Target);

impl FromRequestParts<PgPool> for DirectTarget {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> Result<Self, Response> {
        let auth = authorization::media(&parts.headers, &parts.uri, authorization::Media::Video)
            .map_err(IntoResponse::into_response)?;
        let session = sessions::from_credentials(pool, &auth)
            .await
            .map_err(IntoResponse::into_response)?;
        Target::extract(parts, pool, session).await.map(Self)
    }
}

impl Target {
    async fn extract(parts: &mut Parts, pool: &PgPool, session: Session) -> Result<Self, Response> {
        let Path(path) = Path::<PlaybackPath>::from_request_parts(parts, pool)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
        let item = validation::path_id("itemId", &path.item_id)?;
        let Query(options) = Query::<Options>::try_from_uri(&parts.uri)
            .map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
        options
            .validate(&session)
            .map_err(IntoResponse::into_response)?;
        Ok(Self {
            hls: parts.extensions.get::<crate::Hls>().cloned(),
            access: crate::access::classify(parts),
            pool: pool.clone(),
            session,
            item,
            route: path.stream,
            options,
        })
    }
}

async fn info(target: Target) -> ApiResult<Json<Value>> {
    negotiate(target, Options::default()).await
}

async fn posted(
    target: Target,
    input: Result<Option<Json<Options>>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let request = input
        .map_err(|_| StatusCode::BAD_REQUEST)?
        .map(|Json(value)| value)
        .unwrap_or_default();
    negotiate(target, request).await
}

async fn ceiling(
    pool: &PgPool,
    actor: Uuid,
    access: Access,
    query: Option<u32>,
    body: Option<u32>,
) -> ApiResult<Option<NonZeroU64>> {
    let app = query
        .into_iter()
        .chain(body)
        .filter_map(|n| NonZeroU64::new(u64::from(n)))
        .min();
    let account_remote = if access == Access::Remote {
        limits::get(pool, actor)
            .await
            .map_err(database)?
            .ok_or(StatusCode::UNAUTHORIZED)?
            .remote_bitrate
            .and_then(|n| u64::try_from(n).ok())
            .and_then(NonZeroU64::new)
    } else {
        None
    };
    Ok(Limits {
        app,
        account_remote,
    }
    .for_stream(access))
}

// Average original file rate in bits/s, rounded up. Unknown duration or
// an unrepresentable result never satisfies an explicit maximum.
fn source_rate(file: &Source) -> Option<NonZeroU64> {
    let nanos = u128::try_from(file.duration_ns?).ok().filter(|n| *n != 0)?;
    let bits = u128::try_from(file.byte_length).ok()? * 8_000_000_000;
    NonZeroU64::new(bits.div_ceil(nanos).try_into().ok()?)
}

fn exceeds_limit(rate: Option<NonZeroU64>, limit: Option<NonZeroU64>) -> bool {
    limit.is_some_and(|max| rate.is_none_or(|value| value > max))
}

fn no_compatible_stream() -> Json<Value> {
    Json(json!({"MediaSources":[],"ErrorCode":"NoCompatibleStream"}))
}

async fn negotiate(target: Target, body: Options) -> ApiResult<Json<Value>> {
    let Target {
        ref pool,
        ref session,
        access,
        item,
        options: query,
        hls,
        ..
    } = target;
    body.validate(session)?;
    if let (Some(a), Some(b)) = (query.media_source_id, body.media_source_id)
        && a != b
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let file = query.media_source_id.or(body.media_source_id);
    let sources = sources::available(pool, session.user_id, item, file)
        .await
        .map_err(database)?;
    if sources.is_empty() {
        return Err(StatusCode::NOT_FOUND);
    }
    let play = query
        .enable_direct_play
        .or(body.enable_direct_play)
        .unwrap_or(true);
    let stream = query
        .enable_direct_stream
        .or(body.enable_direct_stream)
        .unwrap_or(true);
    if !play && !stream {
        return Ok(no_compatible_stream());
    }
    let limit = ceiling(
        pool,
        session.user_id,
        access,
        query.max_streaming_bitrate,
        body.max_streaming_bitrate,
    )
    .await?;
    let tracks = tracks_for(pool, session.user_id, &sources).await?;
    let selection = fragments::Selection::from_request(&query, &body)?;
    let remux = !play && selection.is_some();
    let mut plan = None;
    let mut list = Vec::new();
    let mut over_limit = false;
    for file in sources {
        let Some(container) = container(&file.relative_path) else {
            continue;
        };
        let rate = source_rate(&file);
        if exceeds_limit(rate, limit) {
            over_limit = true;
            continue;
        }
        if remux {
            let Some(job) = hls
                .as_ref()
                .and_then(|worker| selection.as_ref()?.plan(worker, &file, &tracks))
            else {
                continue;
            };
            plan = Some((file.id, job));
        }
        let streams = subtitles::available(pool, session.user_id, item, &file, &tracks).await?;
        list.push(media_source(
            &file,
            family(container),
            rate,
            streams,
            play,
            stream,
        ));
        if remux {
            break;
        }
    }
    if list.is_empty() {
        if over_limit || remux {
            return Ok(no_compatible_stream());
        }
        return Err(StatusCode::NOT_FOUND);
    }
    let requested = query
        .play_session_id
        .or(body.play_session_id)
        .filter(|_| remux);
    let id = match requested {
        Some(play) => play,
        None => progress::reserve(pool, session.user_id, session.id, item)
            .await
            .map_err(database)?,
    };
    if let (Some((file_id, job)), Some(hls)) = (plan, hls) {
        let play = progress::Playback {
            actor: session.user_id,
            session_id: session.id,
            play_session_id: id,
            item_id: item,
            file_id,
        };
        let url = hls.register(play, job, requested.is_some()).await?;
        // A successful plan has validated this index against the selected
        // file. The presentation carries just that track.
        if let Some(index) = query.audio_stream_index.or(body.audio_stream_index) {
            list[0]["DefaultAudioStreamIndex"] = json!(index);
        }
        list[0]["TranscodingUrl"] = json!(url);
        list[0]["TranscodingContainer"] = json!("mp4");
        list[0]["TranscodingSubProtocol"] = json!("hls");
    }
    Ok(Json(
        json!({"PlaySessionId":id.simple().to_string(),"MediaSources":list}),
    ))
}

async fn tracks_for(pool: &PgPool, actor: Uuid, files: &[Source]) -> ApiResult<Vec<Stream>> {
    let ids = files.iter().map(|file| file.id).collect::<Vec<_>>();
    sources::streams(pool, actor, &ids).await.map_err(database)
}

// Plezy reads the item before negotiating playback. Apply the same account
// limit here without reserving a play session or contacting the worker.
pub(super) async fn add_item_sources(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    access: Access,
    result: &mut Value,
) -> ApiResult<()> {
    let files = sources::available(pool, actor, item, None)
        .await
        .map_err(database)?;
    if files.is_empty() {
        return Ok(());
    }
    let mut list = Vec::new();
    let limit = ceiling(pool, actor, access, None, None).await?;
    let tracks = tracks_for(pool, actor, &files).await?;
    for file in files {
        let Some(container) = container(&file.relative_path) else {
            continue;
        };
        let rate = source_rate(&file);
        if exceeds_limit(rate, limit) {
            continue;
        }
        let streams = subtitles::available(pool, actor, item, &file, &tracks).await?;
        list.push(media_source(&file, container, rate, streams, true, true));
    }
    if let Some(first) = list.first() {
        // The detail summary follows the first eligible source even when
        // the account bitrate limit rules out the default edition.
        if let Some(name) = first["Container"].as_str() {
            result["Container"] = json!(family(name));
        }
        result["RunTimeTicks"] = first["RunTimeTicks"].clone();
        result["MediaStreams"] = first["MediaStreams"].clone();
        if let Some(video) = first["MediaStreams"]
            .as_array()
            .and_then(|streams| streams.iter().find(|s| s["Type"] == "Video"))
        {
            for field in ["Width", "Height"] {
                if let Some(value) = video.get(field) {
                    result[field] = value.clone();
                }
            }
        }
    } else {
        result["MediaStreams"] = json!([]);
    }
    result["MediaSources"] = Value::Array(list);
    Ok(())
}

fn family(container: &str) -> &str {
    if container == "mp4" {
        MP4_CONTAINERS
    } else {
        container
    }
}

fn media_source(
    file: &Source,
    container: &str,
    rate: Option<NonZeroU64>,
    streams: Vec<Value>,
    play: bool,
    stream: bool,
) -> Value {
    let audio = streams
        .iter()
        .filter(|s| s["Type"] == "Audio")
        .min_by_key(|s| s["IsDefault"] != true)
        .and_then(|s| s["Index"].as_u64());
    let mut dto = json!({
        "Id":file.id.simple().to_string(),
        "Name":file.name,
        "Container":container,
        "Protocol":"File","Type":"Default","VideoType":"VideoFile",
        "SupportsDirectPlay":play,"SupportsDirectStream":stream,"SupportsTranscoding":false,
        "IsRemote":false,"Size":file.byte_length,
        "Bitrate":rate.map(NonZeroU64::get),
        "RunTimeTicks":file.duration_ns.map(|n|n/100),
        "MediaStreams":streams
    });
    if let Some(index) = audio {
        dto["DefaultAudioStreamIndex"] = json!(index);
    }
    dto
}

fn media_stream(track: &Stream, index: usize) -> Value {
    let kind = match track.kind.as_str() {
        "video" => "Video",
        "audio" => "Audio",
        "subtitle" => "Subtitle",
        _ => "Data",
    };
    let codec = track.codec.as_deref().map(|tag| match tag {
        "avc1" | "avc3" | "V_MPEG4/ISO/AVC" => "h264",
        "hevc" | "hvc1" | "hev1" | "V_MPEGH/ISO/HEVC" => "hevc",
        "av01" | "V_AV1" => "av1",
        "mp4a" | "A_AAC" => "aac",
        "A_OPUS" | "Opus" => "opus",
        "A_FLAC" | "fLaC" => "flac",
        "ac-3" | "A_AC3" => "ac3",
        "ec-3" | "A_EAC3" => "eac3",
        "A_TRUEHD" => "truehd",
        "A_DTS" => "dts",
        other => match subtitles::format(other) {
            Some(format) => subtitles::codec(format),
            None => other,
        },
    });
    let mut dto = json!({"Index":index,"Type":kind,"Codec":codec,
        "Profile":track.profile,"Language":track.language,"Title":track.name,
        "Width":track.width,"Height":track.height,"IsDefault":track.is_default,
        "Channels":track.channels,"SampleRate":track.sample_rate,
        "IsForced":track.forced,"IsOriginal":track.original,"IsExternal":false});
    if let Some(fields) = dto.as_object_mut() {
        fields.retain(|_, v| !v.is_null());
    }
    dto
}

fn container(path: &str) -> Option<&'static str> {
    match FilePath::new(path)
        .extension()?
        .to_str()?
        .to_ascii_lowercase()
        .as_str()
    {
        "mp4" => Some("mp4"),
        "mkv" => Some("mkv"),
        _ => None,
    }
}

async fn video(
    DirectTarget(target): DirectTarget,
    headers: HeaderMap,
    method: Method,
) -> ApiResult<Response> {
    let Target {
        access,
        pool,
        session,
        item,
        route,
        options,
        ..
    } = target;
    let extension = match route.as_deref().ok_or(StatusCode::NOT_FOUND)? {
        "stream" => None,
        "stream.mp4" => Some("mp4"),
        "stream.mkv" => Some("mkv"),
        _ => return Err(StatusCode::NOT_FOUND),
    };
    let file = sources::available(&pool, session.user_id, item, options.media_source_id)
        .await
        .map_err(database)?
        .into_iter()
        .next()
        .ok_or(StatusCode::NOT_FOUND)?;
    let format = container(&file.relative_path).ok_or(StatusCode::NOT_FOUND)?;
    // Plezy echoes the full container field from PlaybackInfo for MP4.
    // The URL extension still names a single format.
    if extension.is_some_and(|ext| ext != format)
        || options.container.as_deref().is_some_and(|name| {
            !(name.eq_ignore_ascii_case(format)
                || (format == "mp4" && name.eq_ignore_ascii_case(MP4_CONTAINERS)))
        })
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let limit = ceiling(
        &pool,
        session.user_id,
        access,
        options.max_streaming_bitrate,
        None,
    )
    .await?;
    if exceeds_limit(source_rate(&file), limit) {
        return Err(StatusCode::FORBIDDEN);
    }
    let length = file.byte_length as u64;
    let request = gms_store::slots::Request {
        actor: session.user_id,
        session_id: session.id,
        item_id: item,
        file_id: file.id,
        play_session_id: options.play_session_id,
    };
    let handle = tokio::task::spawn_blocking(move || verified_open(&file))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let response = direct::stream(handle, length, format, &method, &headers).await?;
    if method == Method::GET && response.status().is_success() && length > 0 {
        admission::serve(pool, request, response).await
    } else {
        Ok(response)
    }
}

// Check the same handle that will be served. Never reopen by pathname.
pub(super) fn verified_open(source: &Source) -> Option<File> {
    let file = gms_files::open(
        FilePath::new(&source.root),
        FilePath::new(&source.relative_path),
    )
    .ok()?;
    let metadata = file.metadata().ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    (metadata.dev() == source.fs_device as u64
        && metadata.ino() == source.fs_inode as u64
        && metadata.len() == source.byte_length as u64
        && modified == source.modified_ns as u128)
        .then_some(file)
}
