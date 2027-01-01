// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bound the request before decoding either kind of image upload.

use std::error::Error as _;

use axum::{
    body::{Bytes, to_bytes},
    extract::Request,
    http::{StatusCode, header},
};
use base64ct::{Base64, Encoding};
use gms_store::posters::{self, Format, MAX_BYTES, SaveError};
use http_body_util::LengthLimitError;

use crate::ApiResult;

#[derive(Clone, Copy)]
pub(super) enum Transfer {
    Raw,
    Base64,
}

pub(super) async fn read(request: Request, transfer: Transfer) -> ApiResult<(Format, Bytes)> {
    let limit = match transfer {
        Transfer::Raw => MAX_BYTES,
        Transfer::Base64 => MAX_BYTES.div_ceil(3) * 4,
    };
    let mut types = request.headers().get_all(header::CONTENT_TYPE).iter();
    let declared = match (types.next(), types.next()) {
        (Some(t), None) if t.as_bytes().eq_ignore_ascii_case(b"image/png") => Format::Png,
        (Some(t), None) if t.as_bytes().eq_ignore_ascii_case(b"image/jpeg") => Format::Jpeg,
        _ => return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE),
    };
    let encoded = to_bytes(request.into_body(), limit)
        .await
        .map_err(|error| {
            if error.source().is_some_and(|e| e.is::<LengthLimitError>()) {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            }
        })?;
    if matches!(transfer, Transfer::Raw) {
        return Ok((declared, encoded));
    }
    let encoded = str::from_utf8(&encoded).map_err(|_| StatusCode::BAD_REQUEST)?;
    let data = Base64::decode_vec(encoded).map_err(|_| StatusCode::BAD_REQUEST)?;
    // The last Base64 quartet can encode up to two bytes beyond the limit.
    if data.len() > MAX_BYTES {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok((declared, data.into()))
}

pub(super) async fn artwork(request: Request, transfer: Transfer) -> ApiResult<Bytes> {
    let (declared, data) = read(request, transfer).await?;
    let actual = posters::validate(&data).map_err(|error| match error {
        SaveError::Invalid => StatusCode::BAD_REQUEST,
        SaveError::Database(_) => StatusCode::SERVICE_UNAVAILABLE,
    })?;
    if !matches!(
        (declared, actual),
        (Format::Png, Format::Png) | (Format::Jpeg, Format::Jpeg)
    ) {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    Ok(data)
}
