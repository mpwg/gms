// SPDX-License-Identifier: AGPL-3.0-or-later

//! Private HTTP/1.1 interface on a local Unix socket.

pub mod engine;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    http::{StatusCode, header::CONTENT_TYPE},
    response::IntoResponse,
    routing::{get, post},
};
use engine::Engine;
use gms_types::{
    Component,
    jobs::{Health, Job, Status, VERSION},
};
use uuid::Uuid;

pub fn router(engine: Engine) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/jobs", post(start))
        .route("/v1/jobs/{id}", get(status).delete(cancel))
        .route("/v1/jobs/{id}/init", get(init))
        .route("/v1/jobs/{id}/segments/{index}", get(fragment))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .with_state(engine)
}

async fn health() -> Json<Health> {
    Json(Health {
        component: Component::Transcoder.binary_name().into(),
        version: VERSION,
    })
}

async fn start(
    State(engine): State<Engine>,
    body: Result<Json<Job>, JsonRejection>,
) -> Result<(StatusCode, Json<Status>), StatusCode> {
    let Json(job) = body.map_err(|_| StatusCode::BAD_REQUEST)?;
    let (created, status) = engine.start(job).await?;
    let code = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((code, Json(status)))
}

async fn status(
    State(engine): State<Engine>,
    Path(id): Path<Uuid>,
) -> Result<Json<Status>, StatusCode> {
    engine.status(id).await.map(Json)
}

async fn cancel(
    State(engine): State<Engine>,
    Path(id): Path<Uuid>,
) -> Result<Json<Status>, StatusCode> {
    engine.cancel(id).await.map(Json)
}

async fn init(
    State(engine): State<Engine>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, StatusCode> {
    Ok(([(CONTENT_TYPE, "video/mp4")], engine.init(id).await?))
}

async fn fragment(
    State(engine): State<Engine>,
    Path((id, index)): Path<(Uuid, u32)>,
) -> Result<impl IntoResponse, StatusCode> {
    Ok((
        [(CONTENT_TYPE, "video/iso.segment")],
        engine.fragment(id, index).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_reports_only_worker_identity_and_protocol_version() {
        let root = tempfile::tempdir().unwrap();
        let worker = router(Engine::new(root.path().to_owned()));
        let response = worker
            .oneshot(Request::get("/v1/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        let bytes = to_bytes(response.into_body(), 128).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::json!({"component": "gms-transcoder", "version": 1})
        );
    }
}
