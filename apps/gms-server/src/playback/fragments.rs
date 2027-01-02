// SPDX-License-Identifier: AGPL-3.0-or-later

//! Authenticated fMP4 delivery. A URI identifies one generation of a play.
//! It never grants access or transports credentials.

use super::{Options, Target, ceiling, container, database, exceeds_limit, profile, source_rate};
use crate::{
    ApiResult, Hls,
    hls::{Presentation, unavailable},
    playlist,
};
use axum::{
    Router,
    extract::Path,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use gms_store::{
    slots,
    sources::{Source, Stream},
};
use gms_types::jobs::Job;
use serde::Deserialize;
use sqlx::PgPool;
use std::{num::NonZeroU64, sync::Arc};
use uuid::Uuid;

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Videos/{itemId}/hls/{play}/{job}/index.m3u8", get(index))
        .route("/Videos/{itemId}/hls/{play}/{job}/init.mp4", get(init))
        .route(
            "/Videos/{itemId}/hls/{play}/{job}/segments/{part}",
            get(segment),
        )
}

pub(super) struct Selection<'a> {
    profile: &'a profile::DeviceProfile,
    audio: Option<i32>,
    channels: Option<u32>,
    can_copy: bool,
    start_ns: u64,
}

impl<'a> Selection<'a> {
    pub fn from_request(query: &'a Options, body: &'a Options) -> ApiResult<Option<Self>> {
        let Some(profile) = body.device_profile.as_ref() else {
            return Ok(None);
        };
        let can_copy = [query, body].iter().all(|o| {
            o.allow_audio_stream_copy != Some(false)
                && o.allow_video_stream_copy != Some(false)
                && o.subtitle_stream_index.is_none_or(|n| n == -1)
        });
        let channels = query
            .max_audio_channels
            .into_iter()
            .chain(body.max_audio_channels)
            .min();
        let start_ns = query
            .start_time_ticks
            .or(body.start_time_ticks)
            .unwrap_or(0)
            .checked_mul(100)
            .ok_or(StatusCode::BAD_REQUEST)?;
        Ok(Some(Self {
            profile,
            audio: query.audio_stream_index.or(body.audio_stream_index),
            channels,
            can_copy,
            start_ns,
        }))
    }

    pub fn plan(&self, worker: &Hls, file: &Source, tracks: &[Stream]) -> Option<Job> {
        let limit = self
            .profile
            .max_streaming_bitrate
            .and_then(|n| NonZeroU64::new(n.into()));
        if !self.can_copy
            || container(&file.relative_path) != Some("mkv")
            || exceeds_limit(source_rate(file), limit)
        {
            return None;
        }
        let (video, audio) =
            profile::select(self.profile, tracks, file.id, self.audio, self.channels)?;
        worker.plan(file, video, audio, self.start_ns)
    }
}

#[derive(Deserialize)]
struct Location {
    play: Uuid,
    job: Uuid,
    part: Option<String>,
}

#[derive(Clone, Copy)]
enum Resource {
    Index,
    Init,
    Segment(u32),
}

async fn index(target: Target, Path(path): Path<Location>, method: Method) -> ApiResult<Response> {
    serve(target, path, method, Resource::Index).await
}

async fn init(target: Target, Path(path): Path<Location>, method: Method) -> ApiResult<Response> {
    serve(target, path, method, Resource::Init).await
}

async fn segment(
    target: Target,
    Path(path): Path<Location>,
    method: Method,
) -> ApiResult<Response> {
    let id = path
        .part
        .as_deref()
        .and_then(|part| part.strip_suffix(".m4s"))
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .ok_or(StatusCode::NOT_FOUND)?;
    serve(target, path, method, Resource::Segment(id)).await
}

async fn deliver(hls: &Hls, current: &Presentation, resource: Resource) -> ApiResult<Response> {
    let id = current.job.id;
    let (kind, bytes) = match resource {
        Resource::Index => {
            let ready = hls.ready(current).await?;
            let text = playlist::vod(&ready).ok_or(StatusCode::BAD_GATEWAY)?;
            ("application/vnd.apple.mpegurl", text.into_bytes())
        }
        Resource::Init => ("video/mp4", hls.worker.init(id).await.map_err(unavailable)?),
        Resource::Segment(index) => (
            "video/iso.segment",
            hls.worker.fragment(id, index).await.map_err(unavailable)?,
        ),
    };
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        bytes,
    )
        .into_response())
}

async fn authorize(target: &Target, hls: &Hls, current: &Presentation) -> ApiResult<slots::Lease> {
    let play = current.play;
    let options = &target.options;
    if options.media_source_id.is_some_and(|id| id != play.file_id)
        || options
            .play_session_id
            .is_some_and(|id| id != play.play_session_id)
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let limit = ceiling(
        &target.pool,
        play.actor,
        target.access,
        options.max_streaming_bitrate,
        None,
    )
    .await?;
    let file = super::parts::requested_sources(
        &target.pool,
        play.actor,
        play.item_id,
        Some(play.file_id),
        limit,
    )
    .await?
    .1
    .pop()
    .ok_or(StatusCode::NOT_FOUND)?;
    if !current.same_file(&file) {
        return Err(StatusCode::NOT_FOUND);
    }
    if exceeds_limit(source_rate(&file), limit) {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut tx = target.pool.begin().await.map_err(database)?;
    let lease = slots::admit_in(&mut tx, play.into())
        .await
        .map_err(database)?
        .ok_or(StatusCode::TOO_MANY_REQUESTS)?;
    if !hls.touch(current).await {
        return Err(StatusCode::NOT_FOUND);
    }
    tx.commit().await.map_err(database)?;
    Ok(lease)
}

async fn serve(
    target: Target,
    path: Location,
    method: Method,
    resource: Resource,
) -> ApiResult<Response> {
    if method != Method::GET {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    let hls = target.hls.as_ref().ok_or(StatusCode::NOT_FOUND)?;
    let current: Arc<Presentation> = hls
        .lookup(
            path.play,
            path.job,
            target.session.user_id,
            target.session.id,
            target.item,
        )
        .await?;
    // Unknown fragment addresses must never claim or keep a slot.
    match (resource, current.segment_count()) {
        (Resource::Index, _) | (Resource::Init, Some(_)) => (),
        (Resource::Segment(index), Some(count)) if (index as usize) < count => (),
        _ => return Err(StatusCode::NOT_FOUND),
    }
    let lease = authorize(&target, hls, &current).await?;
    let result = deliver(hls, &current, resource).await;
    if !hls.touch(&current).await {
        return Err(StatusCode::NOT_FOUND);
    }
    if let Err(code) = result {
        hls.stop(current.play, Some(path.job)).await;
        slots::fail(&target.pool, &lease).await.map_err(database)?;
        return Err(code);
    }
    if !slots::renew(&target.pool, &lease).await.map_err(database)? || !hls.touch(&current).await {
        return Err(StatusCode::NOT_FOUND);
    }
    result
}
