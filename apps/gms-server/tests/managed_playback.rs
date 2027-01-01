// SPDX-License-Identifier: AGPL-3.0-or-later

//! Radarr 7.1.2.11103 API v3 snapshots (contracts/arr.md) and Jellyfin 12.4.0
//! Direct Play (contracts/reference). Only an explicit instance-to-root mapping
//! can select the original bytes when IDs and relative paths are identical.

use std::fs;

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, Request, StatusCode, header, request::Builder},
};
use gms_store::{
    accounts,
    catalog::{self, Choice},
    managed::{self, Service},
    scan::scan_root,
    sessions::{self, Device, Login},
};
use sequence::Clip;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

#[path = "../../../xtask/src/bin/fixtures/h264.rs"]
mod h264;
#[path = "../../../xtask/src/bin/fixtures/mp4.rs"]
mod mp4;
#[path = "../../../xtask/src/bin/editions/sequence.rs"]
mod sequence;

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

async fn setup(pool: &PgPool) -> (Router, Uuid, Uuid) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    (app, admin, library)
}

impl Client {
    async fn viewer(
        app: &Router,
        pool: &PgPool,
        admin: Uuid,
        library: Uuid,
        name: &str,
        device: &str,
    ) -> Self {
        let user = accounts::create_user(pool, admin, name, "fixture".into())
            .await
            .unwrap();
        accounts::set_grant(pool, admin, user, library, true)
            .await
            .unwrap();
        let login = sessions::authenticate(
            pool,
            name,
            "fixture".into(),
            Device {
                id: device,
                name: device,
            },
        )
        .await
        .unwrap();
        assert_eq!(login.session.user_id, user);
        Self {
            app: app.clone(),
            login,
        }
    }

    fn authenticated(&self, request: Builder) -> Builder {
        request.header(
            header::AUTHORIZATION,
            format!(
                r#"MediaBrowser DeviceId="{}", Token="{}""#,
                self.login.session.external_id, self.login.token
            ),
        )
    }

    async fn get(&self, path: &str, range: Option<&str>, status: StatusCode) -> (HeaderMap, Bytes) {
        let mut req = self.authenticated(Request::get(path));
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
        (
            parts.headers,
            to_bytes(body, 8 * 1024 * 1024).await.unwrap(),
        )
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
        self.check_bytes(item, source, title, expected).await;
        (item, source)
    }

    async fn check_bytes(&self, item: Uuid, source: Uuid, title: &str, expected: &[u8]) {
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
    let (app, admin, library) = setup(&pool).await;
    let client = Client::viewer(&app, &pool, admin, library, "Lee", "tablet").await;
    let user = client.login.session.user_id;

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

// #8 T2. A change of filename, resolution or duration cannot establish
// continuity between cuts. Only an administrator can confirm the upgrade.
struct Radarr<'a> {
    pool: &'a PgPool,
    admin: Uuid,
    library: Uuid,
    root: Uuid,
    instance: Uuid,
}

impl Radarr<'_> {
    async fn import(&self, file: i32, name: &str) {
        scan_root(self.pool, self.admin, self.root).await.unwrap();
        let movies = json!([{
            "id":7, "title":"Swatches", "year":2026, "path":"/movies/Swatches",
            "hasFile":true, "movieFileId":file
        }]);
        let files = json!([{"id":file,"movieId":7,"relativePath":name}]);
        let report = managed::radarr(
            self.pool,
            self.admin,
            self.instance,
            movies.to_string().as_bytes(),
            files.to_string().as_bytes(),
        )
        .await
        .unwrap();
        assert_eq!(report.linked, 1);
    }

    async fn current(&self, item: Uuid) -> Choice {
        let mut choices =
            catalog::choices(&mut self.pool.acquire().await.unwrap(), self.library, item)
                .await
                .unwrap();
        assert_eq!(choices.len(), 1);
        choices.pop().unwrap()
    }
}

impl Client {
    async fn original(&self, item: Uuid, source: &Choice, clip: Clip, bytes: &[u8]) -> Value {
        let info = self.json(&format!("/Items/{item}/PlaybackInfo")).await;
        let sources = info["MediaSources"].as_array().unwrap();
        assert_eq!(sources.len(), 1);
        let selected = &sources[0];
        assert_eq!(selected["Id"], source.file_id.simple().to_string());
        assert_eq!(selected["SupportsDirectPlay"], true);
        assert_eq!(selected["Size"], bytes.len());
        let (width, height, ticks) = match clip {
            Clip::Same1080 => (1920, 1080, 7_200_000_000_i64),
            Clip::Same2160 => (3840, 2160, 7_200_000_000),
            Clip::Other2160 => (3840, 2160, 4_800_000_000),
        };
        assert_eq!(selected["RunTimeTicks"], ticks);
        let video = selected["MediaStreams"]
            .as_array()
            .unwrap()
            .iter()
            .find(|stream| stream["Type"] == "Video")
            .unwrap();
        assert_eq!(video["Codec"], "h264");
        assert_eq!(video["Width"], width);
        assert_eq!(video["Height"], height);
        self.check_bytes(item, source.file_id, &source.relative_path, bytes)
            .await;
        info
    }

    async fn stop_at(&self, item: Uuid, info: &Value, ticks: i64) {
        for (path, position) in [
            ("/Sessions/Playing", 0),
            ("/Sessions/Playing/Progress", ticks),
            ("/Sessions/Playing/Stopped", ticks),
        ] {
            let report = json!({
                "PlaySessionId": info["PlaySessionId"],
                "MediaSourceId": info["MediaSources"][0]["Id"],
                "ItemId":item.simple().to_string(),
                "PositionTicks":position,
            });
            let request = self
                .authenticated(Request::post(path))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(report.to_string()))
                .unwrap();
            let response = self.app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::NO_CONTENT, "POST {path}");
        }
    }

    async fn position(&self, item: Uuid, choice: &Choice, ticks: i64) {
        let data = self.json(&format!("/UserItems/{item}/UserData")).await;
        assert_eq!(data["PlaybackPositionTicks"], ticks, "personal position");
        let page = self.json("/UserItems/Resume").await;
        if ticks == 0 {
            assert_eq!(page["TotalRecordCount"], 0);
            assert_eq!(page["Items"], json!([]));
            return;
        }
        assert_eq!(page["TotalRecordCount"], 1);
        let rows = page["Items"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row["Id"], item.simple().to_string());
        assert_eq!(
            row["UserData"]["Key"],
            choice.edition_id.simple().to_string()
        );
        assert_eq!(row["UserData"]["PlaybackPositionTicks"], ticks);
        assert_eq!(
            row["MediaSources"],
            json!([{"Id":choice.file_id.simple().to_string()}])
        );
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_a_confirmed_2160p_upgrade_can_resume_both_viewers_at_their_1080p_stops(pool: PgPool) {
    let (app, admin, library) = setup(&pool).await;
    let lee = Client::viewer(&app, &pool, admin, library, "Lee", "tablet").await;
    let jo = Client::viewer(&app, &pool, admin, library, "Jo", "phone").await;
    let viewers = [(&lee, 1_800_000_000_i64), (&jo, 3_600_000_000)]; // 03:00 and 06:00

    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("Swatches");
    fs::create_dir(&folder).unwrap();
    let root = catalog::register_root(
        &mut pool.acquire().await.unwrap(),
        library,
        temp.path().canonicalize().unwrap().to_str().unwrap(),
    )
    .await
    .unwrap();
    let instance = managed::register(&pool, admin, library, Service::Radarr)
        .await
        .unwrap();
    managed::map_root(&pool, admin, instance, "/movies", root)
        .await
        .unwrap();
    let radarr = Radarr {
        pool: &pool,
        admin,
        library,
        root,
        instance,
    };

    let hd = Clip::Same1080.build();
    fs::write(folder.join("Original.mp4"), &hd).unwrap();
    radarr.import(81, "Original.mp4").await;
    let page = lee.json(MOVIES).await;
    assert_eq!(page["TotalRecordCount"], 1);
    assert_eq!(page["Items"][0]["Name"], "Swatches");
    let item = Uuid::parse_str(page["Items"][0]["Id"].as_str().unwrap()).unwrap();
    let original = radarr.current(item).await;
    for (viewer, ticks) in viewers {
        let info = viewer.original(item, &original, Clip::Same1080, &hd).await;
        viewer.stop_at(item, &info, ticks).await;
    }
    for (viewer, ticks) in viewers {
        viewer.position(item, &original, ticks).await;
    }

    // Keep retired files readable on disk. A stale selection must fail even
    // though the previous bytes still exist at their original path.
    let uhd = Clip::Same2160.build();
    fs::write(folder.join("Incoming.mp4"), &uhd).unwrap();
    scan_root(&pool, admin, root).await.unwrap();
    fs::rename(folder.join("Incoming.mp4"), folder.join("Upgrade.mp4")).unwrap();
    radarr.import(82, "Upgrade.mp4").await;
    let pending = radarr.current(item).await;
    assert_eq!(pending.relative_path, "Swatches/Upgrade.mp4");
    assert_ne!(pending.file_id, original.file_id);
    assert_ne!(pending.edition_id, original.edition_id);
    for (viewer, _) in viewers {
        viewer.original(item, &pending, Clip::Same2160, &uhd).await;
        viewer.denied(item, original.file_id).await;
        viewer.position(item, &pending, 0).await;
    }

    managed::confirm_cut(
        &pool,
        admin,
        instance,
        item,
        pending.file_id,
        original.edition_id,
    )
    .await
    .unwrap();
    radarr.import(82, "Upgrade.mp4").await;
    let confirmed = radarr.current(item).await;
    for (viewer, ticks) in viewers {
        viewer.position(item, &confirmed, ticks).await;
        viewer
            .original(item, &confirmed, Clip::Same2160, &uhd)
            .await;
        viewer.denied(item, original.file_id).await;
    }
    assert_eq!(confirmed.file_id, pending.file_id);
    assert_eq!(confirmed.edition_id, original.edition_id);

    let short = Clip::Other2160.build();
    fs::write(folder.join("Short.mp4"), &short).unwrap();
    radarr.import(83, "Short.mp4").await;
    let other = radarr.current(item).await;
    assert_ne!(other.edition_id, confirmed.edition_id);
    for (viewer, _) in viewers {
        viewer.original(item, &other, Clip::Other2160, &short).await;
        viewer.position(item, &other, 0).await;
        viewer.denied(item, original.file_id).await;
        viewer.denied(item, confirmed.file_id).await;
    }
    assert!(fs::read(folder.join("Original.mp4")).unwrap() == hd);
    assert!(fs::read(folder.join("Upgrade.mp4")).unwrap() == uhd);
    // Nothing was erased when the unconfirmed cut became the active source.
    radarr.import(82, "Upgrade.mp4").await;
    assert_eq!(radarr.current(item).await, confirmed);
    for (viewer, ticks) in viewers {
        viewer.position(item, &confirmed, ticks).await;
        viewer.denied(item, other.file_id).await;
    }
}
