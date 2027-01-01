// SPDX-License-Identifier: AGPL-3.0-or-later

//! #50 T3. Synthetic Radarr 7.1.2.11103 and Sonarr 4.0.20.3014 API v3
//! snapshots (contracts/arr.md). Managed ownership supersedes Plex hints
//! without transferring a viewer's playback history between titles.

use std::{fs, io::Read, path::Path};

use gms_arr::identify::Evidence;
use gms_store::{
    accounts,
    catalog::{self, ExternalId, Item, ItemKind},
    identification::{self, Outcome},
    managed::{self, Service},
    progress::{self, Event, Playback, Position},
    resume,
    scan::scan_root,
    sessions::{self, Device},
    sources,
    user_data::{self, Update},
};
use sqlx::PgPool;
use tempfile::TempDir;
use uuid::Uuid;

#[path = "../../../xtask/src/bin/long_movie/movie.rs"]
mod movie;

const STOP: i64 = 19_300_000_000; // 32:10 of the 64:20 synthetic movie.

struct Library {
    pool: PgPool,
    admin: Uuid,
    library: Uuid,
    root: Uuid,
    file: Uuid,
    bytes: Vec<u8>,
    dir: TempDir,
}

impl Library {
    async fn new(pool: PgPool, kind: &str) -> Self {
        let admin = accounts::setup_admin(&pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let library =
            sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ('Test',$1) RETURNING id")
                .bind(kind)
                .fetch_one(&pool)
                .await
                .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        let bytes = movie::build();
        fs::create_dir(path.join("Mystery")).unwrap();
        fs::write(path.join("Mystery/Clip.mp4"), &bytes).unwrap();
        let root = catalog::register_root(
            &mut pool.acquire().await.unwrap(),
            library,
            path.to_str().unwrap(),
        )
        .await
        .unwrap();
        scan_root(&pool, admin, root).await.unwrap();
        let file = sqlx::query_scalar(
            "SELECT id FROM media_files WHERE root_id=$1 AND relative_path='Mystery/Clip.mp4' AND available",
        )
        .bind(root)
        .fetch_one(&pool)
        .await
        .unwrap();
        Self {
            pool,
            admin,
            library,
            root,
            file,
            bytes,
            dir,
        }
    }

    async fn register(&self, service: Service) -> Uuid {
        let instance = managed::register(&self.pool, self.admin, self.library, service)
            .await
            .unwrap();
        managed::map_root(&self.pool, self.admin, instance, "/media", self.root)
            .await
            .unwrap();
        instance
    }

    async fn playable(&self, item: Uuid) {
        let rows = sources::available(&self.pool, self.admin, item, None)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        let source = &rows[0];
        assert_eq!(source.id, self.file);
        let mut bytes = Vec::new();
        gms_files::open(Path::new(&source.root), Path::new(&source.relative_path))
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert!(bytes == self.bytes, "incorrect source bytes");
    }

    async fn unavailable(&self, item: Uuid) {
        let links = catalog::choices(&mut self.pool.acquire().await.unwrap(), self.library, item)
            .await
            .unwrap();
        assert!(links.is_empty(), "stale active edition link");
        let rows = sources::available(&self.pool, self.admin, item, Some(self.file))
            .await
            .unwrap();
        assert!(rows.is_empty(), "retired source is still selectable");
    }

    // Rewatch a previously completed title so that both watched metadata and
    // an independent resume point exist before the change of ownership.
    async fn rewatch(&self, item: Uuid, edition: Uuid) -> Uuid {
        let session = sessions::authenticate(
            &self.pool,
            "Robin",
            "fixture".into(),
            Device {
                id: "tablet",
                name: "Tablet",
            },
        )
        .await
        .unwrap()
        .session;
        let state = user_data::update(
            &self.pool,
            self.admin,
            item,
            Update {
                played: Some(true),
                is_favorite: Some(true),
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert!(state.played && state.is_favorite);
        let play = Playback {
            actor: self.admin,
            session_id: session.id,
            play_session_id: progress::reserve(&self.pool, self.admin, session.id, item)
                .await
                .unwrap(),
            item_id: item,
            file_id: self.file,
        };
        for event in [
            Event::Start(Some(0)),
            Event::Progress(STOP),
            Event::Stop(Some(STOP)),
        ] {
            assert!(progress::report(&self.pool, play, event).await.unwrap());
        }
        assert_eq!(
            progress::resume(&self.pool, self.admin).await.unwrap(),
            [Position {
                item_id: item,
                edition_id: edition,
                file_id: self.file,
                position_ticks: STOP
            }]
        );
        let saved = user_data::get(&self.pool, self.admin, item)
            .await
            .unwrap()
            .unwrap();
        assert!(saved.played && saved.is_favorite);
        assert_eq!(saved.play_count, 2);
        assert_eq!(saved.position_ticks, STOP);
        play.play_session_id
    }

    async fn preserved_history(&self, play: Uuid, first: Uuid, edition: Uuid) {
        assert!(
            progress::resume(&self.pool, self.admin)
                .await
                .unwrap()
                .is_empty()
        );
        let page = resume::page(&self.pool, self.admin, &resume::Filter::default())
            .await
            .unwrap();
        assert_eq!(page.total, 0);
        assert!(page.items.is_empty());
        // History is intentionally absent from the active catalog. Inspect the
        // persisted report to distinguish retirement from destructive deletion.
        let history: (i64, bool, bool, i32) = sqlx::query_as(
            "SELECT p.position_ticks,d.played,d.is_favorite,d.play_count
             FROM playback_sessions p JOIN user_item_data d USING (user_id,item_id)
             WHERE p.id=$1 AND p.user_id=$2 AND p.item_id=$3 AND p.edition_id=$4
               AND p.file_id=$5 AND p.state='stopped' AND NOT p.reset_resume",
        )
        .bind(play)
        .bind(self.admin)
        .bind(first)
        .bind(edition)
        .bind(self.file)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        assert_eq!(history, (STOP, true, true, 2));
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn radarr_takes_over_a_plex_assignment_without_moving_watched_or_resume_state(pool: PgPool) {
    let lib = Library::new(pool, "movies").await;
    let pool = &lib.pool;
    let first = catalog::create_item(
        &mut pool.acquire().await.unwrap(),
        lib.library,
        Item::Movie,
        "Amber",
    )
    .await
    .unwrap();
    identification::record_plex(pool, lib.admin, lib.file, first)
        .await
        .unwrap();
    let resolved = identification::resolve(pool, lib.admin, lib.file)
        .await
        .unwrap();
    let Outcome::Assigned {
        item,
        edition,
        evidence: Evidence::Plex,
    } = resolved
    else {
        panic!("expected a Plex assignment for an unmanaged file, got {resolved:?}");
    };
    assert_eq!(item, first);
    lib.playable(first).await;
    let play = lib.rewatch(first, edition).await;

    let instance = lib.register(Service::Radarr).await;
    let movies =
        br#"[{"id":7,"title":"Blue","path":"/media/Mystery","hasFile":true,"movieFileId":81}]"#;
    let files = br#"[{"id":81,"movieId":7,"relativePath":"Clip.mp4"}]"#;
    let report = managed::radarr(pool, lib.admin, instance, movies, files)
        .await
        .unwrap();
    assert_eq!(report.linked, 1);
    let second = catalog::find_item(
        &mut pool.acquire().await.unwrap(),
        lib.library,
        ExternalId {
            source: "radarr",
            instance: &instance.simple().to_string(),
            kind: ItemKind::Movie,
            value: "7",
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_ne!(first, second);
    // Verify the immediate import effect, then two independent lookups.
    for pass in 0..=2 {
        if pass > 0 {
            assert_eq!(
                identification::resolve(pool, lib.admin, lib.file)
                    .await
                    .unwrap(),
                Outcome::Managed {
                    items: vec![second]
                }
            );
        }
        lib.unavailable(first).await;
        lib.playable(second).await;
        let state = user_data::get(pool, lib.admin, second)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(state.position_ticks, 0);
        assert!(!state.played && !state.is_favorite);
        assert_eq!(state.play_count, 0);
        assert!(state.last_played_date.is_none());
        lib.preserved_history(play, first, edition).await;
    }

    // An explicit withdrawal still outranks the old Plex association.
    // The local file remains present through another complete scan.
    let removed =
        br#"[{"id":7,"title":"Blue","path":"/media/Mystery","hasFile":false,"movieFileId":0}]"#;
    let report = managed::radarr(pool, lib.admin, instance, removed, b"[]")
        .await
        .unwrap();
    assert_eq!(report.absent, 1);
    scan_root(pool, lib.admin, lib.root).await.unwrap();
    for _ in 0..2 {
        assert_eq!(
            identification::resolve(pool, lib.admin, lib.file)
                .await
                .unwrap(),
            Outcome::Managed { items: vec![] }
        );
        lib.unavailable(first).await;
        lib.unavailable(second).await;
        lib.preserved_history(play, first, edition).await;
    }
    assert!(fs::read(lib.dir.path().join("Mystery/Clip.mp4")).unwrap() == lib.bytes);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn resolving_a_managed_double_episode_keeps_both_assignments(pool: PgPool) {
    let lib = Library::new(pool, "shows").await;
    let instance = lib.register(Service::Sonarr).await;
    let series = br#"[{"id":7,"title":"Blue","path":"/media/Mystery"}]"#;
    let episodes = br#"[
       {"id":22,"seriesId":7,"seasonNumber":1,"episodeNumber":3,"title":"Three","episodeFileId":81},
       {"id":23,"seriesId":7,"seasonNumber":1,"episodeNumber":4,"title":"Four","episodeFileId":81}
    ]"#;
    let files = br#"[{"id":81,"seriesId":7,"seasonNumber":1,"relativePath":"Clip.mp4"}]"#;
    let report = managed::sonarr(&lib.pool, lib.admin, instance, series, episodes, files)
        .await
        .unwrap();
    assert_eq!(report.linked, 2);
    let expected: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM items WHERE library_id=$1 AND kind='episode' ORDER BY id",
    )
    .bind(lib.library)
    .fetch_all(&lib.pool)
    .await
    .unwrap();
    assert_eq!(expected.len(), 2);
    for _ in 0..2 {
        let result = identification::resolve(&lib.pool, lib.admin, lib.file)
            .await
            .unwrap();
        let Outcome::Managed { mut items } = result else {
            panic!("expected both managed episodes, got {result:?}");
        };
        items.sort_unstable();
        assert_eq!(items, expected);
        for item in items {
            lib.playable(item).await;
        }
    }
}
