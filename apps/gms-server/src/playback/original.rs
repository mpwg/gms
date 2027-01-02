// SPDX-License-Identifier: AGPL-3.0-or-later

//! Share file validation, byte ranges, rate checks and slot admission with Direct Play.

use super::{
    ApiResult, MP4_CONTAINERS, Target, admission, ceiling, container, exceeds_limit, source_rate,
    verified_open,
};
use crate::direct;
use axum::{
    Router,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::map_response,
    response::Response,
    routing::get,
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use sqlx::PgPool;
use std::time::{Duration, UNIX_EPOCH};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Items/{itemId}/File", get(file))
        .route("/Items/{itemId}/Download", get(download))
        .route_layer(map_response(crate::browse::catalog_error))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Route {
    Stream,
    File,
    Download,
}

async fn file(target: Target, headers: HeaderMap, method: Method) -> ApiResult<Response> {
    serve(target, headers, method, Route::File).await
}

async fn download(target: Target, headers: HeaderMap, method: Method) -> ApiResult<Response> {
    serve(target, headers, method, Route::Download).await
}

fn attachment(path: &str) -> ApiResult<HeaderValue> {
    // Only the basename belongs in either parameter. Remove control and
    // path characters even in the value an RFC 8187-aware client decodes.
    let name = path.rsplit('/').next().ok_or(StatusCode::NOT_FOUND)?;
    let name: String = name
        .chars()
        .map(|c| if c.is_control() || c == '\\' { '_' } else { c })
        .collect();
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && !matches!(c, '"' | '%') {
                c
            } else {
                '_'
            }
        })
        .collect();
    const ESCAPE: percent_encoding::AsciiSet = NON_ALPHANUMERIC
        .remove(b'.')
        .remove(b'-')
        .remove(b'_')
        .remove(b'~');
    let encoded = utf8_percent_encode(&name, &ESCAPE);
    HeaderValue::try_from(format!(
        r#"attachment; filename="{fallback}"; filename*=UTF-8''{encoded}"#
    ))
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

pub(super) async fn serve(
    target: Target,
    headers: HeaderMap,
    method: Method,
    delivery: Route,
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
    let extension = match delivery {
        Route::Download | Route::File => None,
        Route::Stream => match route.as_deref().ok_or(StatusCode::NOT_FOUND)? {
            "stream" => None,
            "stream.mp4" => Some("mp4"),
            "stream.mkv" => Some("mkv"),
            _ => return Err(StatusCode::NOT_FOUND),
        },
    };
    let limit = ceiling(
        &pool,
        session.user_id,
        access,
        options.max_streaming_bitrate,
        None,
    )
    .await?;
    let (item, files) = super::parts::requested_sources(
        &pool,
        session.user_id,
        item,
        options.media_source_id,
        limit,
    )
    .await?;
    let file = files.into_iter().next().ok_or(StatusCode::NOT_FOUND)?;
    if delivery != Route::Stream && !file.can_download {
        return Err(StatusCode::FORBIDDEN);
    }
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
    if exceeds_limit(source_rate(&file), limit) {
        return Err(StatusCode::FORBIDDEN);
    }
    let length = file.byte_length as u64;
    let request = gms_store::slots::Request {
        actor: session.user_id,
        session_id: session.id,
        item_id: item,
        file_id: file.id,
        play_session_id: match delivery {
            Route::Stream => options.play_session_id,
            Route::Download | Route::File => None,
        },
    };
    let suggested = (delivery == Route::Download)
        .then(|| attachment(&file.relative_path))
        .transpose()?;
    let modified_ns = file.modified_ns;
    let handle = tokio::task::spawn_blocking(move || verified_open(&file))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let mut response = direct::stream(handle, length, format, &method, &headers).await?;
    if delivery != Route::Stream && response.status().is_success() {
        let modified = UNIX_EPOCH + Duration::from_nanos(modified_ns as u64);
        let date = HeaderValue::try_from(httpdate::fmt_http_date(modified))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        response.headers_mut().insert(header::LAST_MODIFIED, date);
        if let Some(name) = suggested {
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, name);
        }
    }
    if method == Method::GET && response.status().is_success() && length > 0 {
        admission::serve(pool, request, response, delivery).await
    } else {
        Ok(response)
    }
}
