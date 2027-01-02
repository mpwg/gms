// SPDX-License-Identifier: AGPL-3.0-or-later

//! Direct Play responses for authorized, verified files.

use std::{fs::File, io::SeekFrom, ops::Range};

use axum::{
    body::Body,
    http::{HeaderMap, Method, StatusCode, header},
    response::Response,
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

#[cfg(test)]
mod tests;

/// Serve an original file, with a single optional byte range on GET.
///
/// The caller must authorize the source, verify the open handle and supply
/// its length and container. The response owns the handle while streaming.
///
/// # Errors
///
/// Rejects unknown containers and unsupported methods. A failure to seek
/// produces a server error. Read errors propagate through the response body.
pub async fn stream(
    file: File,
    length: u64,
    container: &str,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Response, StatusCode> {
    let media_type = match container {
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        _ => return Err(StatusCode::NOT_FOUND),
    };
    let selection = match *method {
        Method::GET => select(headers, length),
        Method::HEAD => Selection::Full,
        _ => return Err(StatusCode::METHOD_NOT_ALLOWED),
    };
    let mut response = Response::builder()
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_TYPE, media_type);
    let window = match selection {
        Selection::Full => 0..length,
        Selection::Partial(range) => {
            response = response.status(StatusCode::PARTIAL_CONTENT).header(
                header::CONTENT_RANGE,
                format!("bytes {}-{}/{length}", range.start, range.end - 1),
            );
            range
        }
        Selection::Unsatisfiable => {
            return response
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{length}"))
                .header(header::CONTENT_LENGTH, 0)
                .body(Body::empty())
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let count = window.end - window.start;
    let body = if method == Method::HEAD || count == 0 {
        Body::empty()
    } else {
        let mut file = tokio::fs::File::from_std(file);
        file.seek(SeekFrom::Start(window.start))
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Body::from_stream(ReaderStream::with_capacity(file.take(count), 64 * 1024))
    };
    response
        .header(header::CONTENT_LENGTH, count)
        .body(body)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

enum Selection {
    Full,
    Partial(Range<u64>),
    Unsatisfiable,
}

fn select(headers: &HeaderMap, length: u64) -> Selection {
    let mut fields = headers.get_all(header::RANGE).iter();
    let Some(value) = fields.next().and_then(|field| field.to_str().ok()) else {
        return Selection::Full;
    };
    // RFC 9110 §§13.1.5 and 14.2. No strong validator is available for
    // If-Range. Fall back to the full representation for multipart requests.
    let Some((unit, spec)) = value.split_once('=') else {
        return Selection::Full;
    };
    if !unit.eq_ignore_ascii_case("bytes")
        || headers.contains_key(header::IF_RANGE)
        || fields.next().is_some()
        || spec.contains(',')
    {
        return Selection::Full;
    }
    match byte_range(spec.trim_ascii(), length) {
        Some(range) if range.is_empty() => Selection::Full,
        Some(range) => Selection::Partial(range),
        None => Selection::Unsatisfiable,
    }
}

// Convert the inclusive wire format to a half-open interval (RFC 9110 §14.1.2).
fn byte_range(spec: &str, length: u64) -> Option<Range<u64>> {
    let (first, last) = spec.split_once('-')?;
    if first.is_empty() {
        let suffix = decimal(last)?;
        return (suffix != 0).then(|| length.saturating_sub(suffix)..length);
    }
    let start = decimal(first)?;
    let end = if last.is_empty() {
        length
    } else {
        decimal(last)?.saturating_add(1).min(length)
    };
    (start < end).then_some(start..end)
}

fn decimal(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // A larger decimal is beyond every possible file offset.
    Some(value.parse().unwrap_or(u64::MAX))
}
