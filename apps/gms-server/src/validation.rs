// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 validation responses for missing and invalid request data.

use axum::{
    Json,
    body::Bytes,
    extract::rejection::BytesRejection,
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) fn invalid_value(value: &str) -> Value {
    json!([format!("The value '{value}' is not valid.")])
}

pub(crate) fn path_id(field: &str, value: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(value).map_err(|_| invalid(json!({ (field): invalid_value(value) })))
}

pub(crate) fn is_json(headers: &HeaderMap) -> bool {
    let media_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(media_type.as_str(), "application/json" | "text/json")
        || (media_type.starts_with("application/") && media_type.ends_with("+json"))
}

// Serde can decode structs from positional arrays. Require an object on
// the wire and parse it once so duplicate fields are still detectable.
pub(crate) fn object<T: DeserializeOwned>(
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
    field: &str,
) -> Result<T, Response> {
    if !is_json(headers) {
        return Err(unsupported_media_type());
    }
    let bytes = body.map_err(|error| error.status().into_response())?;
    let bytes = bytes.trim_ascii();
    if bytes.is_empty() || bytes == b"null" {
        return Err(missing(field, true));
    }
    let mut path = String::from("$");
    if bytes.starts_with(b"{") {
        let mut decoder = serde_json::Deserializer::from_slice(bytes);
        match serde_path_to_error::deserialize(&mut decoder) {
            Ok(dto) if decoder.end().is_ok() => return Ok(dto),
            Err(error) => {
                // Include only the field path. The decoder's message can
                // contain a submitted password or other private value.
                let key = error.path().to_string();
                if key != "." && key.len() <= 128 {
                    path.push('.');
                    path.push_str(&key);
                }
            }
            Ok(_) => {}
        }
    }
    Err(invalid(json!({ (path): ["Expected a valid JSON object."],
        (field): [format!("The {field} field is required.")] })))
}

pub(crate) fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "type": "https://tools.ietf.org/html/rfc9110#section-15.5.5",
            "title": "Not Found",
            "status": 404,
        })),
    )
        .into_response()
}

pub(crate) fn missing(field: &str, body: bool) -> Response {
    let mut errors = json!({ (field): [format!("The {field} field is required.")] });
    if body {
        errors[""] = json!(["A non-empty request body is required."]);
    }
    invalid(errors)
}

pub(crate) fn unsupported_media_type() -> Response {
    (
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        Json(json!({
            "type":"https://tools.ietf.org/html/rfc9110#section-15.5.16",
            "title":"Unsupported Media Type",
            "status":415
        })),
    )
        .into_response()
}

pub(crate) fn invalid(errors: Value) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "type": "https://tools.ietf.org/html/rfc9110#section-15.5.1",
            "title": "One or more validation errors occurred.",
            "status": 400,
            "errors": errors,
        })),
    )
        .into_response()
}
