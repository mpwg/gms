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

// Bazarr 1.6.3 calls GET /Library/VirtualFolders after GET /System/Info.
// One separate subtitle credential can cover both services.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn subtitle_client_sees_only_configured_movie_and_show_libraries(pool: PgPool) {
    use gms_store::accounts;
    let app = gms_server::router(pool.clone()).await.unwrap();
    let actor = accounts::setup_admin(&pool, "Operator", "fixture".into())
        .await
        .unwrap();
    let master = Arc::new(MasterKey::new([93; 32]));
    for label in ["Movies", "Shows", "Subtitles", "Unused"] {
        api_keys::create(&pool, actor, &master, label)
            .await
            .unwrap();
    }
    let keys = api_keys::list(&pool, actor, &master).await.unwrap();
    let token = &keys[2].token;
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("remote.key");
    fs::write(&key, "test-service").unwrap();
    let mut rows = Vec::new();
    let mut ids = Vec::new();
    for (name, kind, service) in [
        ("Movies", "movies", Service::Radarr),
        ("Series", "shows", Service::Sonarr),
        ("Other", "movies", Service::Radarr),
    ] {
        let library =
            sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ($1,$2) RETURNING id")
                .bind(name)
                .bind(kind)
                .fetch_one(&pool)
                .await
                .unwrap();
        let instance = managed::register(&pool, actor, library, service)
            .await
            .unwrap();
        if name != "Other" {
            rows.push(
                json!({"instance":instance,"operator":actor,"keyId":keys[rows.len()].id,
                "origin":"http://127.0.0.1:1","apiKeyFile":key,"subtitleKeyIds":[keys[2].id]}),
            );
            ids.push(library);
        }
    }
    let config = dir.path().join("managers.json");
    fs::write(&config, json!(rows).to_string()).unwrap();
    let managers = Managers::start(&pool, &config).expect("a shared subtitle key");
    let app = app
        .layer(Extension(master.clone()))
        .layer(Extension(managers));
    const FOLDERS: &str = "/Library/VirtualFolders";
    for (credential, expected) in [
        ("", 401),
        ("invalid", 401),
        (&keys[0].token, 403),
        (&keys[3].token, 403),
    ] {
        let (code, body) = call(&app, credential, FOLDERS, None).await;
        assert_eq!(code, expected);
        assert!(body.is_empty());
    }
    let (status, body) = call(&app, token, FOLDERS, None).await;
    assert_eq!(status, 200);
    let list: Vec<Value> = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.len(), 2);
    for (index, (name, ty)) in [("Movies", "movies"), ("Series", "tvshows")]
        .into_iter()
        .enumerate()
    {
        let folder = list.iter().find(|f| f["Name"] == name).unwrap();
        assert_eq!(folder["ItemId"], ids[index].simple().to_string());
        assert_eq!(folder["CollectionType"], ty);
        assert_eq!(folder["Locations"], json!([]));
    }
    assert_eq!(call(&app, token, "/Users/Me", None).await.0, 401);
    api_keys::revoke(&pool, actor, token).await.unwrap();
    assert_eq!(call(&app, token, FOLDERS, None).await.0, 401);
    for invalid in [
        json!([0]),
        json!([keys[1].id]),
        json!([keys[2].id, keys[2].id]),
    ] {
        let mut bad = rows.clone();
        bad[0]["subtitleKeyIds"] = invalid;
        fs::write(&config, json!(bad).to_string()).unwrap();
        assert!(Managers::start(&pool, &config).is_err());
    }
}

// Bazarr 1.6.3 shares one credential across movie and series lookups.
// Losing one operator must withdraw only that operator's libraries.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn bazarr_shared_key_keeps_only_enabled_operators(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let channel = async |kind: &str, service| {
        let actor: Uuid = sqlx::query_scalar(
            "INSERT INTO users(username,role,enabled) VALUES ($1,'admin',true) RETURNING id",
        )
        .bind(kind)
        .fetch_one(&pool)
        .await
        .unwrap();
        let library =
            sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ($1,$1) RETURNING id")
                .bind(kind)
                .fetch_one(&pool)
                .await
                .unwrap();
        let instance = managed::register(&pool, actor, library, service)
            .await
            .unwrap();
        (actor, library, instance)
    };
    let (radarr, movies, films) = channel("movies", Service::Radarr).await;
    let (sonarr, shows, tv) = channel("shows", Service::Sonarr).await;
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("media");
    fs::create_dir_all(media.join("Blue")).unwrap();
    fs::write(media.join("Blue/First.mkv"), MKV).unwrap();
    let root = catalog::register_root(
        &mut pool.acquire().await.unwrap(),
        shows,
        media.canonicalize().unwrap().to_str().unwrap(),
    )
    .await
    .unwrap();
    gms_store::scan::scan_root(&pool, sonarr, root)
        .await
        .unwrap();
    managed::map_root(&pool, sonarr, tv, "/media", root)
        .await
        .unwrap();
    managed::sonarr(
        &pool, sonarr, tv,
        br#"[{"id":1,"title":"Blue","year":2025,"path":"/media/Blue","tvdbId":321}]"#,
        br#"[{"id":1,"seriesId":1,"title":"First","seasonNumber":1,"episodeNumber":1,"episodeFileId":1}]"#,
        br#"[{"id":1,"seriesId":1,"relativePath":"First.mkv"}]"#,
    )
    .await
    .unwrap();

    let master = Arc::new(MasterKey::new([67; 32]));
    for label in ["Movies", "Shows", "Bazarr"] {
        api_keys::create(&pool, sonarr, &master, label)
            .await
            .unwrap();
    }
    let keys = api_keys::list(&pool, sonarr, &master).await.unwrap();
    let key = dir.path().join("remote.key");
    fs::write(&key, "test-service").unwrap();
    let row = |operator, instance, key_id| {
        json!({
            "operator":operator, "instance":instance, "keyId":key_id,
            "origin":"http://127.0.0.1:1", "apiKeyFile":key, "subtitleKeyIds":[keys[2].id]
        })
    };
    let config = dir.path().join("managers.json");
    fs::write(
        &config,
        json!([row(radarr, films, keys[0].id), row(sonarr, tv, keys[1].id)]).to_string(),
    )
    .unwrap();
    let app = app
        .layer(Extension(master))
        .layer(Extension(Managers::start(&pool, &config).unwrap()));
    let get = async |route: &str| call(&app, &keys[2].token, route, None).await;
    let disable = async |actor: Uuid| {
        sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
            .bind(actor)
            .execute(&pool)
            .await
            .unwrap();
    };
    let folders = "/Library/VirtualFolders";
    let series = format!(
        "/Items?ParentId={}&Recursive=true&IncludeItemTypes=Series&Fields=Path,ProviderIds&Years=2025",
        shows.simple()
    );
    let movie = format!("{QUERY}&ParentId={}", movies.simple());
    assert_eq!(get(&movie).await.0, 200);
    let (status, body) = get(&series).await;
    assert_eq!(status, 200);
    let expected: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(expected["TotalRecordCount"], 1);
    assert_eq!(expected["Items"][0]["ProviderIds"]["Tvdb"], "321");

    disable(radarr).await;
    let (folder_status, list) = get(folders).await;
    let (series_status, page) = get(&series).await;
    assert_eq!(
        (folder_status, series_status),
        (StatusCode::OK, StatusCode::OK)
    );
    let allowed: Vec<Value> = serde_json::from_slice(&list).unwrap();
    assert_eq!(allowed.len(), 1);
    assert_eq!(allowed[0]["ItemId"], shows.simple().to_string());
    assert_eq!(serde_json::from_slice::<Value>(&page).unwrap(), expected);
    assert_eq!(get(&movie).await.0, 403);

    disable(sonarr).await;
    for route in [folders, &series, &movie] {
        let (status, body) = get(route).await;
        assert_eq!(status, 403, "GET {route}");
        assert!(body.is_empty());
    }
}

#[path = "managed_notifications/subtitles.rs"]
mod subtitles;
