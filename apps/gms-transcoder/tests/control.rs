// SPDX-License-Identifier: AGPL-3.0-or-later

//! Exercise the v1 HTTP boundary separately from the file and process checks.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use gms_transcoder::{engine::Engine, router};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

async fn call(app: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let reply = app.clone().oneshot(request).await.unwrap();
    let code = reply.status();
    let bytes = to_bytes(reply.into_body(), 1024 * 1024).await.unwrap();
    if code.is_success() {
        (code, serde_json::from_slice(&bytes).unwrap())
    } else {
        assert!(bytes.is_empty(), "an error must not echo any request data");
        (code, Value::Null)
    }
}

fn job(id: Uuid) -> Value {
    json!({"version":1,"id":id,"source":"private.mkv",
        "identity":{"device":1,"inode":2,"bytes":42,"modified_ns":0},
        "video":1,"audio":3,"start_ns":4_000_000_000_u64,"target":"fragmented_mp4"})
}

#[tokio::test]
async fn duplicate_posts_have_one_creator_and_one_status_resource() {
    let root = tempfile::tempdir().unwrap();
    let app = router(Engine::new(root.path().canonicalize().unwrap()));
    let id = Uuid::new_v4();
    let submit = || call(&app, "POST", "/v1/jobs", job(id));
    let (a, b) = tokio::join!(submit(), submit());
    let mut codes = [a.0, b.0];
    codes.sort();
    assert_eq!(codes, [StatusCode::OK, StatusCode::CREATED]);
    for reply in [a.1, b.1] {
        assert_eq!(reply["id"], id.to_string());
        assert_eq!(reply["version"], 1);
        assert!(reply.get("source").is_none());
    }
    let path = format!("/v1/jobs/{id}");
    let status = call(&app, "GET", &path, Value::Null).await;
    assert_eq!(status.0, StatusCode::OK);
    assert_eq!(status.1["id"], id.to_string());
    let mut other = job(id);
    other["audio"] = json!(2);
    assert_eq!(
        call(&app, "POST", "/v1/jobs", other).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn bad_sources_unrecognized_fields_and_versions_create_no_job() {
    let root = tempfile::tempdir().unwrap();
    let app = router(Engine::new(root.path().canonicalize().unwrap()));
    for (field, bad, expected) in [
        ("source", json!("../private.mkv"), 400),
        ("source", json!("/outside.mkv"), 400),
        ("token", json!("private-marker"), 400),
        ("version", json!(2), 422),
    ] {
        let id = Uuid::new_v4();
        let mut body = job(id);
        body[field] = bad;
        assert_eq!(
            call(&app, "POST", "/v1/jobs", body).await.0.as_u16(),
            expected
        );
        for suffix in ["", "/init", "/segments/0"] {
            let path = format!("/v1/jobs/{id}{suffix}");
            assert_eq!(
                call(&app, "GET", &path, Value::Null).await.0,
                StatusCode::NOT_FOUND
            );
        }
    }
}
