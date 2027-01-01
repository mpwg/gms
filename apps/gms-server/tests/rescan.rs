// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local GMS acceptance tests for https://github.com/mpwg/gms/issues/4.
//! The HTTP fields follow Jellyfin OpenAPI 12.4.0 (contracts/jellyfin.tsv).
//! The scanner identifies files. The catalog importer explicitly assigns
//! episodes and cuts once, before the rescans under test.

use std::{fs, path::Path};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{Request, StatusCode, header},
};
use gms_store::{
    accounts,
    catalog::{self, Item},
    library_scan::{RootScan, RootStatus, scan_library},
    progress::{self, Event, Playback},
    scan::{self, scan_root},
    sessions::{self, Device, Login},
};
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

// A full 320 s at one frame per second keeps the position resumable after
// Stop. Generate both resolutions in the bitstream and container headers.
const FRAMES: u32 = 320;
const INTERVAL_MS: u32 = 1000;
const POSITION: i64 = 1_200_000_000; // 120 s in 100 ns ticks

#[path = "../../../xtask/src/bin/fixtures"]
mod small {
    use super::{FRAMES, INTERVAL_MS};
    const WIDTH: u32 = 32;
    const HEIGHT: u32 = 16;
    mod h264;
    mod mp4;

    pub fn episode() -> Vec<u8> {
        mp4::wrap(h264::frames(84, 169, 100))
    }
}

#[path = "../../../xtask/src/bin/fixtures"]
mod large {
    use super::{FRAMES, INTERVAL_MS};
    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 32;
    #[expect(
        clippy::duplicate_mod,
        reason = "The fixture encoder compiles its SPS and macroblock count from this resolution"
    )]
    mod h264;
    mod mkv;

    pub fn episode() -> Vec<u8> {
        mkv::wrap(h264::frames(84, 169, 100))
    }

    pub fn double_episode() -> Vec<u8> {
        let first = h264::frames(84, 169, 100).take(160);
        let second = h264::frames(134, 70, 148).take(160);
        mkv::wrap(first.chain(second))
    }
}

struct Show {
    pool: PgPool,
    app: Router,
    login: Login,
    library: Uuid,
    series: Uuid,
    season: Uuid,
}

struct Episode {
    id: Uuid,
    edition: Uuid,
}

impl Show {
    async fn new(pool: PgPool) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let password = Uuid::new_v4().to_string();
        accounts::setup_admin(&pool, "Robin", password.clone())
            .await
            .unwrap();
        let login = sessions::authenticate(
            &pool,
            "Robin",
            password,
            Device {
                id: "player",
                name: "Tablet",
            },
        )
        .await
        .unwrap();
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(kind,name) VALUES ('shows','Shows') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let mut db = pool.acquire().await.unwrap();
        let series = catalog::create_item(&mut db, library, Item::Series, "Blue")
            .await
            .unwrap();
        let season = catalog::create_item(
            &mut db,
            library,
            Item::Season {
                series_id: series,
                number: 1,
            },
            "Season 1",
        )
        .await
        .unwrap();
        Self {
            pool,
            app,
            login,
            library,
            series,
            season,
        }
    }

    async fn register(&self, path: &Path) -> Uuid {
        let root = catalog::register_root(
            &mut self.pool.acquire().await.unwrap(),
            self.library,
            path.to_str().unwrap(),
        )
        .await
        .unwrap();
        self.scan(root).await.unwrap();
        root
    }

    async fn scan(&self, root: Uuid) -> Result<(), scan::ScanError> {
        scan_root(&self.pool, self.login.session.user_id, root).await
    }

    async fn source(&self, root: Uuid, path: &str) -> Uuid {
        sqlx::query_scalar(
            "SELECT id FROM media_files WHERE root_id=$1 AND relative_path=$2 AND available",
        )
        .bind(root)
        .bind(path)
        .fetch_optional(&self.pool)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("missing catalog source {path}"))
    }

    async fn episode(&self, number: i32, files: &[Uuid]) -> Episode {
        let mut db = self.pool.acquire().await.unwrap();
        let id = catalog::create_item(
            &mut db,
            self.library,
            Item::Episode {
                season_id: self.season,
                number,
            },
            &format!("Episode {number}"),
        )
        .await
        .unwrap();
        let edition = catalog::edition(&mut db, id, "Original").await.unwrap();
        for file in files {
            catalog::link_file(&mut db, edition, *file).await.unwrap();
        }
        Episode { id, edition }
    }

    async fn get(&self, path: &str) -> Bytes {
        let request = Request::get(path)
            .header(
                header::AUTHORIZATION,
                format!(r#"MediaBrowser Token="{}""#, self.login.token),
            )
            .body(Body::empty())
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "GET {path}");
        to_bytes(response.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap()
    }

    async fn json(&self, path: &str) -> Value {
        serde_json::from_slice(&self.get(path).await).unwrap()
    }

    async fn check_stream(&self, episode: &Episode, source: Uuid, original: &[u8]) {
        let bytes = self
            .get(&format!(
                "/Videos/{}/stream?static=true&mediaSourceId={}",
                episode.id.simple(),
                source.simple()
            ))
            .await;
        assert!(
            bytes.as_ref() == original,
            "the selected source returned different bytes"
        );
    }

    async fn check_inventory(&self, episodes: &[Uuid], file_count: i64) {
        let page = self
            .json(&format!("/Shows/{}/Episodes", self.series.simple()))
            .await;
        assert_eq!(page["TotalRecordCount"], episodes.len());
        let items = page["Items"].as_array().unwrap();
        assert_eq!(items.len(), episodes.len());
        for (item, expected) in items.iter().zip(episodes) {
            assert_eq!(item["Id"], expected.simple().to_string());
            assert_eq!(item["SeriesId"], self.series.simple().to_string());
            assert_eq!(item["SeasonId"], self.season.simple().to_string());
        }
        // Include hidden, unassigned and retired rows so they cannot mask duplicates.
        let counts: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM items WHERE kind='episode'),
                    (SELECT count(*) FROM editions), (SELECT count(*) FROM media_files),
                    (SELECT count(*) FROM tracks)",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap();
        let expected = episodes.len() as i64;
        assert_eq!(counts, (expected, expected, file_count, file_count));
    }

    async fn save_progress(&self, episode: &Episode, source: Uuid) {
        let session = &self.login.session;
        let play = Playback {
            actor: session.user_id,
            session_id: session.id,
            item_id: episode.id,
            file_id: source,
            play_session_id: progress::reserve(&self.pool, session.user_id, session.id, episode.id)
                .await
                .unwrap(),
        };
        for event in [
            Event::Start(None),
            Event::Progress(POSITION),
            Event::Stop(None),
        ] {
            assert!(progress::report(&self.pool, play, event).await.unwrap());
        }
        self.check_resume(episode, source).await;
    }

    async fn check_resume(&self, episode: &Episode, source: Uuid) {
        let page = self.json("/UserItems/Resume").await;
        assert_eq!(page["TotalRecordCount"], 1);
        let item = &page["Items"][0];
        assert_eq!(item["Id"], episode.id.simple().to_string());
        assert_eq!(
            item["UserData"]["Key"],
            episode.edition.simple().to_string()
        );
        assert_eq!(item["MediaSources"][0]["Id"], source.simple().to_string());
        assert_eq!(item["UserData"]["PlaybackPositionTicks"], POSITION);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t1_rename_preserves_one_episode_one_cut_both_qualities_and_resume(pool: PgPool) {
    let show = Show::new(pool).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap();
    fs::write(folder.join("small.mp4"), small::episode()).unwrap();
    fs::write(folder.join("large.mkv"), large::episode()).unwrap();
    let root = show.register(&folder).await;
    let small = show.source(root, "small.mp4").await;
    let large = show.source(root, "large.mkv").await;
    let episode = show.episode(1, &[small, large]).await;
    show.check_inventory(&[episode.id], 2).await;
    show.save_progress(&episode, large).await;

    fs::rename(folder.join("large.mkv"), folder.join("renamed.mkv")).unwrap();
    for _ in 0..2 {
        show.scan(root).await.unwrap();
        show.check_inventory(&[episode.id], 2).await;
        show.check_resume(&episode, large).await;
        assert_eq!(show.source(root, "renamed.mkv").await, large);
        assert_eq!(show.source(root, "small.mp4").await, small);
        let info = show
            .json(&format!("/Items/{}/PlaybackInfo", episode.id.simple()))
            .await;
        let sources = info["MediaSources"].as_array().unwrap();
        assert_eq!(sources.len(), 2);
        for (id, width, height) in [(small, 32, 16), (large, 64, 32)] {
            let source = sources
                .iter()
                .find(|s| s["Id"] == id.simple().to_string())
                .unwrap();
            assert_eq!(source["RunTimeTicks"], 3_200_000_000_i64);
            let video = &source["MediaStreams"][0];
            assert_eq!(video["Codec"], "h264");
            assert_eq!(video["Width"], width);
            assert_eq!(video["Height"], height);
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t2_distinct_episodes_still_play_the_same_file_after_rescan(pool: PgPool) {
    let show = Show::new(pool).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap();
    let clip = large::double_episode();
    let filename = "Blue - S01E03-E04.mkv";
    fs::write(folder.join(filename), &clip).unwrap();
    let root = show.register(&folder).await;
    let file = show.source(root, filename).await;
    let third = show.episode(3, &[file]).await;
    let fourth = show.episode(4, &[file]).await;
    assert_ne!(third.id, fourth.id);

    show.scan(root).await.unwrap();
    for (number, episode) in [(3, &third), (4, &fourth)] {
        let id = episode.id.simple();
        let item = show.json(&format!("/Items/{id}")).await;
        assert_eq!(item["Id"], id.to_string());
        assert_eq!(item["Type"], "Episode");
        assert_eq!(item["IndexNumber"], number);
        assert_eq!(item["SeasonId"], show.season.simple().to_string());
        let info = show.json(&format!("/Items/{id}/PlaybackInfo")).await;
        let sources = info["MediaSources"].as_array().unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0]["Id"], file.simple().to_string());
        show.check_stream(episode, file, &clip).await;
    }
    show.check_inventory(&[third.id, fourth.id], 1).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t3_offline_root_preserves_progress_while_a_sibling_updates(pool: PgPool) {
    let show = Show::new(pool).await;
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let archive = base.join("Archive");
    let online = base.join("Online");
    let offline = base.join("Disconnected");
    fs::create_dir(&archive).unwrap();
    fs::create_dir(&online).unwrap();
    let first_bytes = large::episode();
    let second_bytes = small::episode();
    fs::write(archive.join("one.mkv"), &first_bytes).unwrap();
    fs::write(online.join("two.mp4"), &second_bytes).unwrap();
    let first_root = show.register(&archive).await;
    let second_root = show.register(&online).await;
    let first_file = show.source(first_root, "one.mkv").await;
    let second_file = show.source(second_root, "two.mp4").await;
    let first = show.episode(1, &[first_file]).await;
    let second = show.episode(2, &[second_file]).await;
    show.save_progress(&first, first_file).await;
    show.check_inventory(&[first.id, second.id], 2).await;

    // A media root is the atomic unit of reconciliation. A failed root
    // must not prevent a separate root of the same library from advancing.
    fs::rename(&archive, &offline).unwrap();
    fs::rename(online.join("two.mp4"), online.join("moved.mp4")).unwrap();
    let results = scan_library(&show.pool, show.login.session.user_id, show.library)
        .await
        .unwrap();
    assert_eq!(results.len(), 2);
    assert!(results.contains(&RootScan {
        root_id: first_root,
        status: RootStatus::Unavailable
    }));
    assert!(results.contains(&RootScan {
        root_id: second_root,
        status: RootStatus::Scanned
    }));
    assert_eq!(show.source(first_root, "one.mkv").await, first_file);
    assert_eq!(show.source(second_root, "moved.mp4").await, second_file);
    show.check_resume(&first, first_file).await;
    show.check_inventory(&[first.id, second.id], 2).await;
    show.check_stream(&second, second_file, &second_bytes).await;

    fs::rename(&offline, &archive).unwrap();
    let results = scan_library(&show.pool, show.login.session.user_id, show.library)
        .await
        .unwrap();
    assert_eq!(results.len(), 2);
    assert!(
        results
            .iter()
            .all(|root| root.status == RootStatus::Scanned)
    );
    assert_eq!(show.source(first_root, "one.mkv").await, first_file);
    assert_eq!(show.source(second_root, "moved.mp4").await, second_file);
    show.check_inventory(&[first.id, second.id], 2).await;
    show.check_resume(&first, first_file).await;
    show.check_stream(&first, first_file, &first_bytes).await;
    show.check_stream(&second, second_file, &second_bytes).await;
}
