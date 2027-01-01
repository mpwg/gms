// SPDX-License-Identifier: AGPL-3.0-or-later

//! Radarr 7.1.2.11103 API v3 snapshots (contracts/arr.md) and Jellyfin 12.4.0
//! Direct Play (contracts/reference). Only an explicit instance-to-root mapping
//! can select the original bytes when IDs and relative paths are identical.

use std::fs;

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use gms_store::{
    accounts, catalog,
    managed::{self, Service},
    scan::scan_root,
    sessions::{self, Device, Login},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

#[path = "../../../xtask/src/bin/fixtures/h264.rs"]
mod h264;
#[path = "../../../xtask/src/bin/fixtures/mp4.rs"]
mod mp4;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
const FRAMES: u32 = 16;
const INTERVAL_MS: u32 = 125;

const FILES: &[u8] = br#"[{"id":7,"movieId":7,"relativePath":"Decoy (2000).mp4"}]"#;
const MOVIES: &str = "/Items?includeItemTypes=Movie";
const RANGE: &str = "bytes=1024-1535";

struct Client {
    app: Router,
    login: Login,
}

impl Client {
    async fn login(app: Router, pool: &PgPool) -> Self {
        let login = sessions::authenticate(
            pool,
            "Lee",
            "fixture".into(),
            Device {
                id: "tablet",
                name: "Tablet",
            },
        )
        .await
        .unwrap();
        Self { app, login }
    }

    async fn get(&self, path: &str, range: Option<&str>, status: StatusCode) -> (HeaderMap, Bytes) {
        let mut req = Request::get(path).header(
            header::AUTHORIZATION,
            format!(
                r#"MediaBrowser DeviceId="tablet", Token="{}""#,
                self.login.token
            ),
        );
        if let Some(value) = range {
            req = req.header(header::RANGE, value);
        }
        let response = self
            .app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), status, "GET {path}");
        let (parts, body) = response.into_parts();
        (parts.headers, to_bytes(body, 1024 * 1024).await.unwrap())
    }

    async fn json(&self, path: &str) -> Value {
        let (_, bytes) = self.get(path, None, StatusCode::OK).await;
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn check_movie(&self, items: &[Value], title: &str, expected: &[u8]) -> (Uuid, Uuid) {
        let movie = items.iter().find(|item| item["Name"] == title).unwrap();
        let item = Uuid::parse_str(movie["Id"].as_str().unwrap()).unwrap();
        let info = self.json(&format!("/Items/{item}/PlaybackInfo")).await;
        let sources = info["MediaSources"].as_array().unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0]["SupportsDirectPlay"], true);
        let source = Uuid::parse_str(sources[0]["Id"].as_str().unwrap()).unwrap();
        let url = stream(item, source);
        let (_, full) = self.get(&url, None, StatusCode::OK).await;
        assert!(full == expected, "wrong original bytes for {title}");
        let (headers, part) = self
            .get(&url, Some(RANGE), StatusCode::PARTIAL_CONTENT)
            .await;
        assert_eq!(
            headers[header::CONTENT_RANGE],
            format!("bytes 1024-1535/{}", expected.len())
        );
        assert!(part == expected[1024..1536], "wrong byte range for {title}");
        (item, source)
    }

    async fn denied(&self, item: Uuid, source: Uuid) {
        for range in [None, Some(RANGE)] {
            let (_, body) = self
                .get(&stream(item, source), range, StatusCode::NOT_FOUND)
                .await;
            assert!(body.is_empty());
        }
    }
}

fn stream(item: Uuid, source: Uuid) -> String {
    format!(
        "/Videos/{}/stream.mp4?Static=true&MediaSourceId={}",
        item.simple(),
        source.simple()
    )
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn radarr_instances_with_the_same_ids_and_paths_play_only_their_own_files(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let admin = accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let user = accounts::create_user(&pool, admin, "Lee", "fixture".into())
        .await
        .unwrap();
    let library: Uuid = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    accounts::set_grant(&pool, admin, user, library, true)
        .await
        .unwrap();
    let client = Client::login(app, &pool).await;

    let east = mp4::wrap(h264::frames(134, 70, 148));
    let west = mp4::wrap(h264::frames(84, 169, 100));
    assert_eq!(east.len(), west.len());
    assert_ne!(&east[1024..1536], &west[1024..1536]);
    let temp = tempfile::tempdir().unwrap();
    let mut mappings = Vec::new();
    for (title, bytes) in [("East", &east), ("West", &west)] {
        let dir = temp.path().join(title);
        fs::create_dir_all(dir.join("Decoy")).unwrap();
        fs::write(dir.join("Decoy/Decoy (2000).mp4"), bytes).unwrap();
        let root = catalog::register_root(
            &mut pool.acquire().await.unwrap(),
            library,
            dir.canonicalize().unwrap().to_str().unwrap(),
        )
        .await
        .unwrap();
        scan_root(&pool, admin, root).await.unwrap();
        let instance = managed::register(&pool, admin, library, Service::Radarr)
            .await
            .unwrap();
        let movies =
            json!([{"id":7, "title":title, "path":"/movies/Decoy", "movieFileId":7}]).to_string();
        let report = managed::radarr(&pool, admin, instance, movies.as_bytes(), FILES)
            .await
            .unwrap();
        assert_eq!(report.unresolved, 1);
        assert_eq!(report.linked, 0);
        mappings.push((root, instance, movies));
    }
    assert_eq!(client.json(MOVIES).await["Items"], json!([]));

    let east_instance = mappings[0].1;
    for (root, instance, movies) in mappings {
        managed::map_root(&pool, admin, instance, "/movies", root)
            .await
            .unwrap();
        let report = managed::radarr(&pool, admin, instance, movies.as_bytes(), FILES)
            .await
            .unwrap();
        assert_eq!(report.linked, 1);
    }
    let page = client.json(MOVIES).await;
    let items = page["Items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let (east_item, east_source) = client.check_movie(items, "East", &east).await;
    let (west_item, west_source) = client.check_movie(items, "West", &west).await;
    assert_ne!(east_item, west_item);
    assert_ne!(east_source, west_source);
    client.denied(east_item, west_source).await;
    client.denied(west_item, east_source).await;

    let absent =
        br#"[{"id":7,"title":"East","path":"/movies/Decoy","hasFile":false,"movieFileId":0}]"#;
    let report = managed::radarr(&pool, admin, east_instance, absent, b"[]")
        .await
        .unwrap();
    assert_eq!(report.absent, 1);
    client.denied(east_item, east_source).await;
    let remaining = client.json(MOVIES).await;
    let items = remaining["Items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    client.check_movie(items, "West", &west).await;

    accounts::set_grant(&pool, admin, user, library, false)
        .await
        .unwrap();
    assert_eq!(client.json(MOVIES).await["Items"], json!([]));
    client.denied(east_item, east_source).await;
    client.denied(west_item, west_source).await;
}
