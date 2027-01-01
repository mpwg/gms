// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared request and response rules for GMS administrative operations.

use axum::{
    Json,
    extract::{FromRequest, FromRequestParts, Request},
    http::{HeaderValue, StatusCode, header, request::Parts},
    response::Response,
};
use gms_store::accounts::Role;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{ApiResult, sessions};

pub(super) async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(super) struct Admin(pub(super) Uuid);

impl FromRequestParts<PgPool> for Admin {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> ApiResult<Self> {
        let session =
            sessions::current(pool, &parts.headers)
                .await
                .map_err(|status| match status {
                    StatusCode::INTERNAL_SERVER_ERROR => StatusCode::SERVICE_UNAVAILABLE,
                    other => other,
                })?;
        if session.role != Role::Admin {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(Self(session.user_id))
    }
}

pub(super) async fn object<T: DeserializeOwned>(request: Request) -> ApiResult<T> {
    // Struct deserialization also accepts positional arrays. Retain the
    // original object so duplicate fields are rejected during decoding.
    let Json(raw) = Json::<Box<RawValue>>::from_request(request, &())
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if !raw.get().starts_with('{') {
        return Err(StatusCode::BAD_REQUEST);
    }
    serde_json::from_str(raw.get()).map_err(|_| StatusCode::BAD_REQUEST)
}
