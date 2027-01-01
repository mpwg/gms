// SPDX-License-Identifier: AGPL-3.0-or-later

//! Direct Play contracts for MP4 and MKV, using a local PostgreSQL cluster.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use gms_store::{
    accounts, catalog, scan,
    sessions::{self, Device},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::fs;
use tempfile::TempDir;
use tower::ServiceExt;
use uuid::Uuid;

#[path = "../../../xtask/src/bin/fixtures/clips.rs"]
mod clips;

fn original(container: &str) -> Vec<u8> {
    if container == "mp4" {
        clips::amber_mp4()
    } else {
        clips::blue_mkv()
    }
}

struct Library {
    app: Router,
    token: String,
    library: Uuid,
    user: Uuid,
    admin: Uuid,
    item: Uuid,
    source: Uuid,
    dir: TempDir,
}

impl Library {
    async fn new(pool: &PgPool, container: &str) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let user = accounts::create_user(pool, admin, "Lee", "fixture".into())
            .await
            .unwrap();
        let library: Uuid = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES ('Films','movies') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        accounts::set_grant(pool, admin, user, library, true)
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join(format!("amber.{container}")), original(container)).unwrap();
        let root_id = catalog::register_root(
            &mut pool.acquire().await.unwrap(),
            library,
            root.to_str().unwrap(),
        )
        .await
        .unwrap();
        scan::scan_root(pool, admin, root_id).await.unwrap();
        let mut db = pool.acquire().await.unwrap();
        let item = catalog::create_item(&mut db, library, catalog::Item::Movie, "Amber")
            .await
            .unwrap();
        let edition = catalog::edition(&mut db, item, "Original").await.unwrap();
        let source: Uuid = sqlx::query_scalar("SELECT id FROM media_files WHERE root_id=$1")
            .bind(root_id)
            .fetch_one(&mut *db)
            .await
            .unwrap();
        catalog::link_file(&mut db, edition, source).await.unwrap();
        drop(db);
        let token = sessions::authenticate(
            pool,
            "Lee",
            "fixture".into(),
            Device {
                id: "tablet",
                name: "Tablet",
            },
        )
        .await
        .unwrap()
        .token;
        Self {
            app,
            token,
            library,
            user,
            admin,
            item,
            source,
            dir,
        }
    }

    async fn read(
        &self,
        method: &str,
        path: &str,
        range: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut req = Request::builder().method(method).uri(path).header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser DeviceId="tablet", Token="{}""#, self.token),
        );
        if let Some(value) = range {
            req = req.header(header::RANGE, value);
        }
        let body = if let Some(value) = body {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        } else {
            Body::empty()
        };
        let result = self
            .app
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let (response, body) = result.into_parts();
        (
            response.status,
            response.headers,
            to_bytes(body, 1024 * 1024).await.unwrap().to_vec(),
        )
    }

    fn info(&self) -> String {
        format!("/Items/{}/PlaybackInfo", self.item.simple())
    }
    fn url(&self, container: &str) -> String {
        format!(
            "/Videos/{}/stream{container}?Static=true&MediaSourceId={}",
            self.item.simple(),
            self.source.simple()
        )
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn mp4_head_and_get_match_original(pool: PgPool) {
    check_source(&pool, "mp4").await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn matroska_head_and_get_match_original(pool: PgPool) {
    check_source(&pool, "mkv").await;
}

async fn check_source(pool: &PgPool, container: &str) {
    let fixture = Library::new(pool, container).await;
    let original = original(container);
    for (method, body) in [
        ("GET", None),
        (
            "POST",
            Some(json!({"MediaSourceId":fixture.source.simple().to_string()})),
        ),
    ] {
        let (status, _, data) = fixture.read(method, &fixture.info(), None, body).await;
        assert_eq!(status, StatusCode::OK);
        let info: Value = serde_json::from_slice(&data).unwrap();
        let source = &info["MediaSources"][0];
        assert_eq!(
            source["Container"],
            if container == "mp4" {
                "mov,mp4,m4a,3gp,3g2,mj2"
            } else {
                "mkv"
            }
        );
        assert_eq!(source["RunTimeTicks"], 20_000_000);
        assert_eq!(source["MediaStreams"][0]["Codec"], "h264");
        assert_eq!(source["MediaStreams"][0]["Width"], 64);
        assert_eq!(source["MediaStreams"][0]["Height"], 48);
        assert_eq!(source["Id"], fixture.source.simple().to_string());
        assert_eq!(source["Size"], original.len());
        assert_eq!(source["SupportsDirectPlay"], true);
        assert_eq!(source["SupportsTranscoding"], false);
        assert!(source.get("Path").is_none());
        assert!(Uuid::parse_str(info["PlaySessionId"].as_str().unwrap()).is_ok());
    }
    for suffix in [String::new(), format!(".{container}")] {
        let url = fixture.url(&suffix);
        let (status, headers, body) = fixture.read("HEAD", &url, None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_LENGTH], original.len().to_string());
        assert!(body.is_empty());
        let (status, _, body) = fixture.read("GET", &url, None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, original);
        for (start, end) in [(512, 1023), (100, 199)] {
            let (status, headers, body) = fixture
                .read("GET", &url, Some(&format!("bytes={start}-{end}")), None)
                .await;
            assert_eq!(status, StatusCode::PARTIAL_CONTENT);
            assert_eq!(
                headers[header::CONTENT_RANGE],
                format!("bytes {start}-{end}/{}", original.len())
            );
            assert_eq!(body, &original[start..=end]);
        }
        let (status, headers, body) = fixture
            .read(
                "GET",
                &url,
                Some(&format!("bytes={}-", original.len())),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            headers[header::CONTENT_RANGE],
            format!("bytes */{}", original.len())
        );
        assert!(body.is_empty());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn wrong_source_replaced_file_and_revoked_grant_never_supply_bytes(pool: PgPool) {
    let fixture = Library::new(&pool, "mp4").await;
    let url = fixture.url(".mp4");
    let other: Uuid = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Restricted','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut db = pool.acquire().await.unwrap();
    let root = catalog::register_root(&mut db, other, "/fixture/hidden")
        .await
        .unwrap();
    let hidden = Uuid::new_v4();
    catalog::save_file(&mut db, other, root, hidden, "hidden.mp4")
        .await
        .unwrap();
    drop(db);
    let spoof = url.replace(
        &fixture.source.simple().to_string(),
        &hidden.simple().to_string(),
    );
    for path in [spoof, fixture.url(".mkv")] {
        let (status, _, body) = fixture.read("GET", &path, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.is_empty());
    }
    let (status, _, body) = fixture
        .read(
            "POST",
            &fixture.info(),
            None,
            Some(json!({"MediaSourceId":hidden})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.is_empty());
    fs::write(
        fixture.dir.path().join("amber.mp4"),
        b"unscanned replacement",
    )
    .unwrap();
    let (status, _, body) = fixture.read("GET", &url, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.is_empty());
    accounts::set_grant(&pool, fixture.admin, fixture.user, fixture.library, false)
        .await
        .unwrap();
    for path in [fixture.info(), url] {
        let (status, _, body) = fixture.read("GET", &path, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.is_empty());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn all_playback_routes_require_a_live_session_and_reject_user_substitution(pool: PgPool) {
    let fixture = Library::new(&pool, "mp4").await;
    for (url, methods) in [
        (fixture.info(), ["GET", "POST"]),
        (fixture.url(""), ["GET", "HEAD"]),
        (fixture.url(".mp4"), ["GET", "HEAD"]),
    ] {
        for method in methods {
            let response = fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(&url)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
    }
    let body = Some(json!({"UserId":fixture.admin}));
    assert_eq!(
        fixture.read("POST", &fixture.info(), None, body).await.0,
        StatusCode::FORBIDDEN
    );
    let query = format!("{}&DeviceId=wrong", fixture.url(""));
    assert_eq!(
        fixture.read("GET", &query, None, None).await.0,
        StatusCode::FORBIDDEN
    );
    let path = format!("{}?userId={}", fixture.info(), fixture.admin);
    assert_eq!(
        fixture.read("GET", &path, None, None).await.0,
        StatusCode::FORBIDDEN
    );
    let path = format!("{}&MediaSourceId=bad", fixture.url(""));
    assert_eq!(
        fixture.read("GET", &path, None, None).await.0,
        StatusCode::BAD_REQUEST
    );
    let path = format!("{}&container=mkv", fixture.url(""));
    assert_eq!(
        fixture.read("GET", &path, None, None).await.0,
        StatusCode::NOT_FOUND
    );
    let body = Some(json!({"EnableDirectPlay":false,"EnableDirectStream":false}));
    let (_, _, data) = fixture.read("POST", &fixture.info(), None, body).await;
    let info: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(info["ErrorCode"], "NoCompatibleStream");
    assert_eq!(info["MediaSources"], json!([]));
}
