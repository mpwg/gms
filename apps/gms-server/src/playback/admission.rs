// SPDX-License-Identifier: AGPL-3.0-or-later

//! Charge a playback slot before sending media bytes. Completing a byte
//! range is not a stop event. The player can seek or request the next one.

use std::{io, time::Duration};

use axum::{
    body::{Body, BodyDataStream, Bytes},
    http::{StatusCode, header},
    response::Response,
};
use futures_util::{StreamExt, stream::try_unfold};
use gms_store::slots::{self, Lease, Request};
use sqlx::PgPool;
use tokio::time::Instant;

use crate::ApiResult;

const HEARTBEAT: Duration = Duration::from_secs(30);

struct Transfer {
    pool: PgPool,
    lease: Lease,
    data: BodyDataStream,
    remaining: u64,
    renew_at: Instant,
}

impl Transfer {
    async fn chunk(mut self) -> io::Result<Option<(Bytes, Self)>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        let bytes = match self.data.next().await {
            Some(Ok(bytes)) if bytes.len() as u64 <= self.remaining => bytes,
            result => {
                let _ = slots::fail(&self.pool, &self.lease).await;
                return Err(match result {
                    Some(Err(error)) => io::Error::other(error),
                    Some(Ok(_)) => io::ErrorKind::InvalidData.into(),
                    None => io::ErrorKind::UnexpectedEof.into(),
                });
            }
        };
        // Recheck after the read so a stalled file or a slow client cannot
        // resume a transfer on an expired slot. No detached task is needed.
        if Instant::now() >= self.renew_at {
            if !slots::renew(&self.pool, &self.lease)
                .await
                .map_err(io::Error::other)?
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.renew_at = Instant::now() + HEARTBEAT;
        }
        self.remaining -= bytes.len() as u64;
        Ok(Some((bytes, self)))
    }
}

pub(super) async fn serve(
    pool: PgPool,
    request: Request,
    response: Response,
    delivery: super::original::Route,
) -> ApiResult<Response> {
    if request.play_session_id.is_some_and(|id| id.is_nil()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (parts, body) = response.into_parts();
    let remaining = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    use super::original::Route;
    let lease = match delivery {
        Route::Stream => slots::admit(&pool, request).await,
        Route::Download | Route::File => slots::admit_download(&pool, request).await,
    }
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .ok_or(StatusCode::TOO_MANY_REQUESTS)?;
    let transfer = Transfer {
        pool,
        lease,
        data: body.into_data_stream(),
        remaining,
        renew_at: Instant::now() + HEARTBEAT,
    };
    Ok(Response::from_parts(
        parts,
        Body::from_stream(try_unfold(transfer, Transfer::chunk)),
    ))
}
