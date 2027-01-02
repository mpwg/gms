// SPDX-License-Identifier: AGPL-3.0-or-later

//! WebVTT VOD segments on the selected source's original timeline.

use super::{Format, Origin, Subtitle, response, source_file, webvtt};
use crate::{ApiResult, validation};
use axum::{
    http::{Method, StatusCode},
    response::{Response, Result as HttpResult},
};
use sqlx::PgPool;
use std::fmt::Write;
use uuid::Uuid;

const SECOND: u64 = 10_000_000;
const MAX_SEGMENTS: u64 = 16_384;

fn segment_length(query: &str) -> HttpResult<u32> {
    let mut values = url::form_urlencoded::parse(query.as_bytes())
        .filter(|(k, _)| k.eq_ignore_ascii_case("segmentLength"));
    let Some((_, value)) = values.next() else {
        return Err(validation::missing("segmentLength", false).into());
    };
    if let Ok(seconds @ 1..) = value.parse::<i32>()
        && values.next().is_none()
    {
        return Ok(seconds as u32);
    }
    Err(validation::invalid(
        serde_json::json!({"segmentLength":["Expected a positive segment length."]}),
    )
    .into())
}

pub(super) async fn get(
    pool: &PgPool,
    actor: Uuid,
    target: &Subtitle,
    query: &str,
    method: Method,
) -> HttpResult<Response> {
    let seconds = segment_length(query)?;
    let file = source_file(pool, actor, target.item, target.source).await?;
    let duration = file
        .duration_ns
        .and_then(|ns| u64::try_from(ns / 100).ok())
        .filter(|ticks| *ticks != 0)
        .ok_or(StatusCode::NOT_FOUND)?;
    let origin = Origin::resolve(pool, actor, target).await?;
    let format = origin.format();
    if format == Format::Pgs {
        return Err(StatusCode::NOT_FOUND.into());
    }
    let bytes = tokio::task::spawn_blocking(move || {
        // A stale or unsupported source must not advertise broken segments.
        let data = origin.read(&file).ok_or(StatusCode::NOT_FOUND)?;
        let window = webvtt::Window {
            add_time_map: true,
            copy_timestamps: true,
            ..webvtt::Window::default()
        };
        webvtt::render(format, &data, window).map_err(|_| StatusCode::NOT_FOUND)?;
        manifest(duration, seconds)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    Ok(response(method, "application/vnd.apple.mpegurl", bytes)?)
}

fn manifest(duration: u64, seconds: u32) -> ApiResult<Vec<u8>> {
    let length = u64::from(seconds) * SECOND;
    if duration.div_ceil(length) > MAX_SEGMENTS {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut text = format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:{seconds}\n#EXT-X-VERSION:3\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n"
    );
    let mut start = 0;
    while start < duration {
        let end = duration.min(start.saturating_add(length));
        let ticks = end - start;
        let interval = format!("{}.{:07}", ticks / SECOND, ticks % SECOND);
        let interval = interval.trim_end_matches('0').trim_end_matches('.');
        // Use relative URLs. The session credential stays in the request header.
        writeln!(text,"#EXTINF:{interval},\nstream.vtt?CopyTimestamps=true&AddVttTimeMap=true&StartPositionTicks={start}&EndPositionTicks={end}").expect("write to string");
        start = end;
    }
    text.push_str("#EXT-X-ENDLIST\n");
    Ok(text.into_bytes())
}
