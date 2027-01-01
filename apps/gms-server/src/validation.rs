// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 validation responses for missing and invalid request data.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) fn invalid_value(value: &str) -> Value {
    json!([format!("The value '{value}' is not valid.")])
}

pub(crate) fn path_id(field: &str, value: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(value).map_err(|_| invalid(json!({ (field): invalid_value(value) })))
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
