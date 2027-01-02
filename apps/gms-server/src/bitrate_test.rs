// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin network probes run independently of media playback and its slots.

use axum::{
    body::Body,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{Response, Result as HttpResult},
};
use futures_util::stream::try_unfold;
use serde_json::json;
use sqlx::PgPool;

use crate::{sessions, validation};

fn response_length(query: &str) -> Result<usize, Response> {
    let size = url::form_urlencoded::parse(query.as_bytes())
        .find(|(name, _)| name.eq_ignore_ascii_case("size"));
    let requested = match size {
        None => 102_400,
        Some((_, value)) if value.trim().is_empty() => {
            return Err(validation::invalid(json!({
                "size": [format!("The value '{value}' is invalid.")]
            })));
        }
        Some((_, value)) => value
            .trim()
            .parse::<i32>()
            .map_err(|_| validation::invalid(json!({"size": validation::invalid_value(&value)})))?,
    };
    if !(1..=100_000_000).contains(&requested) {
        return Err(validation::invalid(json!({
            "size": ["The requested size must be greater than or equal to 1 and less than or equal to 100000000"]
        })));
    }
    // Jellyfin 12.4.0 returns the whole power-of-two buffer, at least 16 bytes.
    Ok((requested.max(16) as usize).next_power_of_two())
}

async fn chunk(remaining: usize) -> Result<Option<(Vec<u8>, usize)>, getrandom::Error> {
    if remaining == 0 {
        return Ok(None);
    }
    let count = remaining.min(64 * 1024);
    let mut bytes = vec![0; count];
    getrandom::fill(&mut bytes)?;
    Ok(Some((bytes, remaining - count)))
}

pub(super) async fn probe(State(pool): State<PgPool>, request: Request) -> HttpResult<Response> {
    sessions::current(&pool, request.headers()).await?;
    let length = response_length(request.uri().query().unwrap_or_default())?;
    let body = Body::from_stream(try_unfold(length, chunk));
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, length)
        .body(body)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into())
}

#[cfg(test)]
mod tests {
    use super::response_length;

    #[test]
    fn the_largest_allowed_probe_rounds_up_after_validating_the_requested_size() {
        assert_eq!(response_length("size=67108864").unwrap(), 67_108_864);
        assert_eq!(response_length("size=67108865").unwrap(), 134_217_728);
        assert_eq!(response_length("size=100000000").unwrap(), 134_217_728);
        assert!(response_length("size=100000001").is_err());
    }
}
