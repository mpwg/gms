// SPDX-License-Identifier: AGPL-3.0-or-later

//! Built-in Jellyfin connection, Radarr 7.1.2.11103 and Sonarr 4.0.20.3014.
//! See contracts/arr.md. All remote resources in this test are synthetic.

use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Extension, Json, Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode},
    routing::get,
};
use gms_server::Managers;
use gms_store::{
    api_keys::{self, MasterKey},
    catalog,
    managed::{self, Service},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const QUERY: &str =
    "/Items?Years=2025&Recursive=true&Fields=Path,ProviderIds&IncludeItemTypes=Movie";
const UPDATE: &str = "/Library/Media/Updated";
const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
    \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
    \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
    \xe1\x83\x9f\x81\x02";

async fn call(
    router: &Router,
    token: &str,
    path: &str,
    payload: Option<Value>,
) -> (StatusCode, Vec<u8>) {
    let mut request = Request::builder()
        .method(if payload.is_some() { "POST" } else { "GET" })
        .uri(path);
    if !token.is_empty() {
        request = request
            .header("Authorization", format!(r#"MediaBrowser Token="{token}""#))
            .header("X-MediaBrowser-Token", token);
    }
    let body = payload
        .map(|p| Body::from(p.to_string()))
        .unwrap_or_default();
    let response = router
        .clone()
        .oneshot(
            request
                .header("content-type", "application/json")
                .body(body)
                .unwrap(),
        )
        .await
        .unwrap();
    (
        response.status(),
        to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
}

async fn wait_for(router: &Router, token: &str, count: usize) -> Value {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let (status, body) = call(router, token, QUERY, None).await;
            assert_eq!(status, 200);
            let page: Value = serde_json::from_slice(&body).unwrap();
            if page["TotalRecordCount"] == count {
                return page;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("manager refresh did not converge")
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn built_in_updates_pull_authoritative_data_only_for_the_bound_key(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let actor: Uuid = sqlx::query_scalar(
        "INSERT INTO users (username,role,enabled) VALUES ('Operator','admin',true) RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let library = sqlx::query_scalar(
        "INSERT INTO libraries (name,kind) VALUES ('Test','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("media");
    fs::create_dir_all(media.join("Amber")).unwrap();
    fs::write(media.join("Amber/Wrong.mkv"), MKV).unwrap();
    let root = catalog::register_root(
        &mut pool.acquire().await.unwrap(),
        library,
        media.canonicalize().unwrap().to_str().unwrap(),
    )
    .await
    .unwrap();
    let instance = managed::register(&pool, actor, library, Service::Radarr)
        .await
        .unwrap();
    managed::map_root(&pool, actor, instance, "/remote", root)
        .await
        .unwrap();
    let master = Arc::new(MasterKey::new([7; 32]));
    for label in ["Manager", "Unrelated"] {
        api_keys::create(&pool, actor, &master, label)
            .await
            .unwrap();
    }
    let keys = api_keys::list(&pool, actor, &master).await.unwrap();
    let token = &keys[0].token;
    let mode = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(tokio::sync::Notify::new());
    let notify = failed.clone();
    let incomplete = Arc::new(tokio::sync::Notify::new());
    let reject = incomplete.clone();
    let delayed = Arc::new(tokio::sync::Notify::new());
    let waiting = delayed.clone();
    let resume = Arc::new(tokio::sync::Notify::new());
    let release = resume.clone();
    let state = mode.clone();
    let endpoint = Router::new().route(
        "/api/v3/movie",
        get(move |headers: HeaderMap| {
            let state = state.clone();
            let notify = notify.clone();
            let reject = reject.clone();
            let waiting = waiting.clone();
            let release = release.clone();
            async move {
                if headers
                    .get("x-api-key")
                    .is_none_or(|v| v != "synthetic-manager-key")
                {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                let mut item =
                    json!({"id":7,"title":"Amber","year":2025,"path":"/remote/Amber","tmdbId":123});
                match state.load(Ordering::SeqCst) {
                    0 => {
                        item["movieFileId"] = json!(9);
                        item["movieFile"] = json!({"id":9,"movieId":7,"relativePath":"Wrong.mkv"});
                    }
                    1 => {
                        notify.notify_one();
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                    3 => reject.notify_one(),
                    4 => {
                        waiting.notify_one();
                        release.notified().await;
                        item["hasFile"] = json!(false);
                    }
                    _ => item["hasFile"] = json!(false),
                }
                Ok(Json(vec![item]))
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let remote = tokio::spawn(async move { axum::serve(socket, endpoint).await.unwrap() });
    let key = dir.path().join("service.key");
    fs::write(&key, "synthetic-manager-key\n").unwrap();
    let config = dir.path().join("managers.json");
    let row = json!({"instance":instance,"operator":actor,"keyId":keys[0].id,"origin":format!("http://{addr}"),"apiKeyFile":key});
    fs::write(&config, json!([row]).to_string()).unwrap();
    let managers = Managers::start(&pool, &config).unwrap();
    let router = app
        .layer(Extension(master.clone()))
        .layer(Extension(managers));
    let changed = json!({"Updates":[{"Path":"/untrusted/other","UpdateType":"Created"}]});
    assert_eq!(
        call(&router, "", UPDATE, Some(changed.clone())).await.0,
        401
    );
    assert_eq!(
        call(&router, &keys[1].token, UPDATE, Some(changed.clone()))
            .await
            .0,
        403
    );
    assert_eq!(call(&router, &keys[1].token, QUERY, None).await.0, 403);
    assert_eq!(
        call(&router, token, UPDATE, Some(json!({"Updates":false})))
            .await
            .0,
        400
    );
    let initial = wait_for(&router, token, 1).await;
    let item = &initial["Items"][0];
    assert_eq!(item["Name"], "Amber");
    assert_eq!(item["Type"], "Movie");
    assert_eq!(item["ProductionYear"], 2025);
    assert_eq!(item["Path"], "/remote/Amber");
    assert_eq!(item["ProviderIds"]["Tmdb"], "123");
    let (_, bytes) = call(&router, token, &QUERY.replace("2025", "2024"), None).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["TotalRecordCount"],
        0
    );
    assert_eq!(call(&router, token, "/Users/Me", None).await.0, 401);
    // The next request in this one-worker queue is a barrier. Its arrival
    // proves that the previous response has already been processed.
    let refresh = async |value, observed: &tokio::sync::Notify| {
        mode.store(value, Ordering::SeqCst);
        assert_eq!(
            call(&router, token, UPDATE, Some(changed.clone())).await.0,
            204
        );
        tokio::time::timeout(Duration::from_secs(4), observed.notified())
            .await
            .unwrap();
    };
    let generation = async || {
        sqlx::query_scalar::<_, i64>("SELECT scan_generation FROM media_roots WHERE id=$1")
            .bind(root)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let first = generation().await;
    fs::rename(media.join("Amber"), media.join("Blue")).unwrap();
    refresh(3, &incomplete).await;
    refresh(1, &failed).await;
    assert_eq!(
        generation().await,
        first,
        "incomplete response published a scan"
    );
    assert_eq!(wait_for(&router, token, 1).await, initial);
    fs::rename(media.join("Blue"), media.join("Amber")).unwrap();
    refresh(4, &delayed).await;
    let newer = br#"[{"id":7,"title":"Updated","year":2025,"path":"/remote/Amber",
        "movieFileId":9,"movieFile":{"id":9,"movieId":7,"relativePath":"Wrong.mkv"}}]"#;
    managed::radarr(&pool, actor, instance, newer, b"[]")
        .await
        .unwrap();
    resume.notify_one();
    refresh(1, &failed).await;
    assert_eq!(generation().await, first, "an older response won the race");
    assert_eq!(
        wait_for(&router, token, 1).await["Items"][0]["Name"],
        "Updated"
    );
    mode.store(2, Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(
            call(&router, token, UPDATE, Some(changed.clone())).await.0,
            204
        );
    }
    wait_for(&router, token, 0).await;
    api_keys::revoke(&pool, actor, token).await.unwrap();
    assert_eq!(call(&router, token, UPDATE, Some(changed)).await.0, 401);
    assert_eq!(call(&router, token, QUERY, None).await.0, 401);
    remote.abort();
}
