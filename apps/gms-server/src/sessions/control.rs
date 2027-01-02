// SPDX-License-Identifier: AGPL-3.0-or-later

//! A successful control request forwards an event. Only the player can
//! report a change in playback state.

use super::{
    command_input::{self, Command},
    current, media_request, session_status,
    socket::{Connections, Delivery},
};
use axum::{
    Extension, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, RawQuery, State, rejection::BytesRejection},
    http::{HeaderMap, Method, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response, Result as HttpResult},
    routing::post,
};
use gms_store::{
    active_sessions,
    sessions::{Session, SessionError},
};
use sqlx::PgPool;
use uuid::Uuid;

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Sessions/Viewing", post(viewing))
        .route("/Sessions/{sessionId}/Viewing", post(display))
        .route("/Sessions/{sessionId}/Playing", post(play))
        .route("/Sessions/{sessionId}/Playing/{command}", post(playstate))
        .route("/Sessions/{sessionId}/Command/{command}", post(general))
        .route("/Sessions/{sessionId}/System/{command}", post(general))
        .route("/Sessions/{sessionId}/Command", post(full))
        .route("/Sessions/{sessionId}/Message", post(message))
        .route(
            "/Sessions/{sessionId}/User/{userId}",
            post(membership).delete(membership),
        )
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

async fn membership(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    method: Method,
    Path((id, user)): Path<(String, String)>,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let member = crate::validation::path_id("userId", &user)?;
    let target = Uuid::parse_str(&id).map_err(|_| problem(StatusCode::NOT_FOUND))?;
    gms_store::session_members::change(&pool, &actor, target, member, method == Method::POST)
        .await
        .map_err(|error| problem(crate::account_status(error)))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn send(
    pool: &PgPool,
    sockets: Connections,
    actor: Session,
    id: &str,
    command: Command,
) -> HttpResult<StatusCode> {
    let target = Uuid::parse_str(id).map_err(|_| problem(StatusCode::NOT_FOUND))?;
    let delivery = Delivery { actor, command };
    match delivery.authorized(pool, target).await {
        Ok(true) => sockets.dispatch(target, delivery)?,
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

async fn play(
    State(pool): State<PgPool>,
    Extension(sockets): Extension<Connections>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let request = media_request::play(query.as_deref())?;
    let command = request.command(actor.user_id);
    send(&pool, sockets, actor, &id, command).await
}

async fn display(
    State(pool): State<PgPool>,
    Extension(sockets): Extension<Connections>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let request = media_request::display(query.as_deref())?;
    send(&pool, sockets, actor, &id, request.command()).await
}

async fn viewing(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let (id, item) = media_request::viewing(query.as_deref())?;
    let target = id
        .as_deref()
        .map(Uuid::parse_str)
        .transpose()
        .map_err(|_| problem(StatusCode::NOT_FOUND))?
        .unwrap_or(actor.id);
    match active_sessions::view(&pool, &actor, target, item).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(problem(StatusCode::NOT_FOUND).into()),
        Err(SessionError::InvalidDevice) => Err(problem(StatusCode::BAD_REQUEST).into()),
        Err(error) => Err(session_status(error).into()),
    }
}
