// SPDX-License-Identifier: AGPL-3.0-or-later

//! A successful control request forwards an event. Only the player can
//! report a change in playback state.

use super::{
    command_input::{self, Command},
    current, session_status,
    socket::Connections,
};
use axum::{
    Extension, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, RawQuery, State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response, Result as HttpResult},
    routing::post,
};
use gms_store::{
    session_control,
    sessions::{Session, SessionError},
};
use sqlx::PgPool;
use uuid::Uuid;

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Sessions/{sessionId}/Playing/{command}", post(playstate))
        .route("/Sessions/{sessionId}/Command/{command}", post(general))
        .route("/Sessions/{sessionId}/System/{command}", post(general))
        .route("/Sessions/{sessionId}/Command", post(full))
        .route("/Sessions/{sessionId}/Message", post(message))
        .route_layer(DefaultBodyLimit::max(16 * 1024))
}

fn problem(status: StatusCode) -> Response {
    (
        status,
        [(CONTENT_TYPE, "text/plain")],
        "Error processing request.",
    )
        .into_response()
}

async fn send(
    pool: &PgPool,
    sockets: Connections,
    actor: Session,
    id: &str,
    command: Command,
) -> HttpResult<StatusCode> {
    let target = Uuid::parse_str(id).map_err(|_| problem(StatusCode::NOT_FOUND))?;
    match session_control::authorize(pool, &actor, target).await {
        Ok(true) => sockets.dispatch(actor, target, command)?,
        Ok(false) => return Err(problem(StatusCode::NOT_FOUND).into()),
        Err(SessionError::Forbidden) => return Err(problem(StatusCode::FORBIDDEN).into()),
        Err(error) => return Err(session_status(error).into()),
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn playstate(
    State(pool): State<PgPool>,
    Extension(sockets): Extension<Connections>,
    headers: HeaderMap,
    Path((id, name)): Path<(String, String)>,
    RawQuery(query): RawQuery,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let command = command_input::playstate(actor.user_id, &name, query.as_deref())?;
    send(&pool, sockets, actor, &id, command).await
}

async fn general(
    State(pool): State<PgPool>,
    Extension(sockets): Extension<Connections>,
    headers: HeaderMap,
    Path((id, name)): Path<(String, String)>,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let command = command_input::general(actor.user_id, &name)?;
    send(&pool, sockets, actor, &id, command).await
}

async fn full(
    State(pool): State<PgPool>,
    Extension(sockets): Extension<Connections>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let command = command_input::full(actor.user_id, &headers, body)?;
    send(&pool, sockets, actor, &id, command).await
}

async fn message(
    State(pool): State<PgPool>,
    Extension(sockets): Extension<Connections>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let command = command_input::message(&headers, body)?;
    send(&pool, sockets, actor, &id, command).await
}
