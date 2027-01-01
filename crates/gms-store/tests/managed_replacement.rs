// SPDX-License-Identifier: AGPL-3.0-or-later

//! #8 T2/T4. Synthetic Radarr v7.1.2.11103 API v3 movie and moviefile
//! arrays. GMS must preserve history without moving positions across cuts.
//! https://raw.githubusercontent.com/Radarr/Radarr/v7.1.2.11103/src/Radarr.Api.V3/openapi.json

use std::fs;

use gms_arr::SnapshotError;
use gms_store::{
    accounts,
    catalog::{self, Choice, ExternalId, ItemKind},
    managed::{self, Error, Report, Service},
    progress::{self, Event, Playback},
    resume,
    scan::scan_root,
    sessions::{self, Device},
    sources, user_data,
};
use sqlx::PgPool;
use tempfile::TempDir;
use uuid::Uuid;

const MOVIE: &[u8] =
    br#"[{"id":7,"title":"Amber","path":"/movies/Amber","hasFile":true,"movieFileId":81}]"#;
const FILE: &[u8] = br#"[{"id":81,"movieId":7,"relativePath":"First.mkv"}]"#;
const ABSENT: &[u8] =
    br#"[{"id":7,"title":"Amber","path":"/movies/Amber","hasFile":false,"movieFileId":0}]"#;
const ORIGINAL: &str = "Amber/First.mkv";

// Matroska v4 with track 1, two-channel Opus and no declared duration.
const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
                  \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
                  \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
                  \xe1\x83\x9f\x81\x02";

struct Film {
    pool: PgPool,
    actor: Uuid,
    library: Uuid,
    instance: Uuid,
    root: Uuid,
    dir: TempDir,
    item: Uuid,
    original: Choice,
    viewers: [(Playback, i64); 2],
}

async fn watch(
    pool: &PgPool,
    actor: Uuid,
    library: Uuid,
    name: &str,
    item: Uuid,
    file: Uuid,
    ticks: i64,
) -> (Playback, i64) {
    let viewer = accounts::create_user(pool, actor, name, "fixture".into())
        .await
        .unwrap();
    accounts::set_grant(pool, actor, viewer, library, true)
        .await
        .unwrap();
    let session = sessions::authenticate(pool, name, "fixture".into(), Device { id: name, name })
        .await
        .unwrap()
        .session;
    let play = Playback {
        actor: viewer,
        session_id: session.id,
        play_session_id: progress::reserve(pool, viewer, session.id, item)
            .await
            .unwrap(),
        item_id: item,
        file_id: file,
    };
    for event in [Event::Start(Some(0)), Event::Stop(Some(ticks))] {
        assert!(progress::report(pool, play, event).await.unwrap());
    }
    (play, ticks)
}

impl Film {
    async fn new(pool: PgPool) -> Self {
        let actor = accounts::setup_admin(&pool, "Operator", "fixture".into())
            .await
            .unwrap();
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES ('Films','movies') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("Amber")).unwrap();
        fs::write(dir.path().join(ORIGINAL), MKV).unwrap();
        let root = catalog::register_root(
            &mut pool.acquire().await.unwrap(),
            library,
            dir.path().canonicalize().unwrap().to_str().unwrap(),
        )
        .await
        .unwrap();
        scan_root(&pool, actor, root).await.unwrap();
        let instance = managed::register(&pool, actor, library, Service::Radarr)
            .await
            .unwrap();
        managed::map_root(&pool, actor, instance, "/movies", root)
            .await
            .unwrap();
        assert_eq!(
            managed::radarr(&pool, actor, instance, MOVIE, FILE)
                .await
                .unwrap()
                .linked,
            1
        );
        let item = catalog::find_item(
            &mut pool.acquire().await.unwrap(),
            library,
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
        let mut choices = catalog::choices(&mut pool.acquire().await.unwrap(), library, item)
            .await
            .unwrap();
        assert_eq!(choices.len(), 1);
        let original = choices.pop().unwrap();
        assert_eq!(original.relative_path, ORIGINAL);
        let viewers = [
            watch(
                &pool,
                actor,
                library,
                "Lee",
                item,
                original.file_id,
                6_000_000_000,
            )
            .await,
            watch(
                &pool,
                actor,
                library,
                "Jo",
                item,
                original.file_id,
                9_000_000_000,
            )
            .await,
        ];
        let film = Self {
            pool,
            actor,
            library,
            instance,
            root,
            dir,
            item,
            original,
            viewers,
        };
        film.check_original().await;
        film
    }

    async fn import(&self, movie: &[u8], files: &[u8]) -> Result<Report, Error> {
        managed::radarr(&self.pool, self.actor, self.instance, movie, files).await
    }

    async fn choices(&self) -> Vec<Choice> {
        catalog::choices(
            &mut self.pool.acquire().await.unwrap(),
            self.library,
            self.item,
        )
        .await
        .unwrap()
    }

    async fn rescan(&self) {
        scan_root(&self.pool, self.actor, self.root).await.unwrap();
        assert_eq!(fs::read(self.dir.path().join(ORIGINAL)).unwrap(), MKV);
    }

    async fn check_original(&self) {
        assert_eq!(
            self.choices().await.as_slice(),
            std::slice::from_ref(&self.original)
        );
        for (play, ticks) in self.viewers {
            let visible = sources::available(&self.pool, play.actor, self.item, None)
                .await
                .unwrap();
            assert_eq!(visible.len(), 1);
            assert_eq!(visible[0].id, self.original.file_id);
            let page = resume::page(&self.pool, play.actor, &resume::Filter::default())
                .await
                .unwrap();
            assert_eq!(page.total, 1);
            let row = &page.items[0];
            assert_eq!(row.entry.id, self.item);
            assert_eq!(row.file_id, self.original.file_id);
            assert_eq!(row.edition_id, self.original.edition_id);
            assert_eq!(row.data.position_ticks, ticks);
        }
    }

    async fn check_retired(&self, replacement: Option<Uuid>) {
        for (play, ticks) in self.viewers {
            let available = sources::available(&self.pool, play.actor, self.item, None)
                .await
                .unwrap();
            assert_eq!(
                available.iter().map(|source| source.id).collect::<Vec<_>>(),
                replacement.as_slice()
            );
            let old = sources::available(&self.pool, play.actor, self.item, Some(play.file_id))
                .await
                .unwrap();
            assert!(old.is_empty());
            if replacement.is_none() {
                assert!(matches!(
                    progress::reserve(&self.pool, play.actor, play.session_id, self.item).await,
                    Err(sqlx::Error::RowNotFound)
                ));
            }
            let retry = Playback {
                play_session_id: Uuid::new_v4(),
                ..play
            };
            assert!(
                !progress::report(&self.pool, retry, Event::Start(Some(0)))
                    .await
                    .unwrap()
            );
            assert!(
                progress::resume(&self.pool, play.actor)
                    .await
                    .unwrap()
                    .is_empty()
            );
            let page = resume::page(&self.pool, play.actor, &resume::Filter::default())
                .await
                .unwrap();
            assert_eq!(page.total, 0);
            assert!(page.items.is_empty());
            let state = user_data::get(&self.pool, play.actor, self.item)
                .await
                .unwrap();
            assert_eq!(state.map(|s| s.position_ticks), replacement.map(|_| 0));
            let saved: i64 = sqlx::query_scalar(
                "SELECT position_ticks FROM playback_sessions WHERE id=$1 AND user_id=$2
                 AND item_id=$3 AND edition_id=$4 AND file_id=$5 AND state='stopped'",
            )
            .bind(play.play_session_id)
            .bind(play.actor)
            .bind(self.item)
            .bind(self.original.edition_id)
            .bind(self.original.file_id)
            .fetch_one(&self.pool)
            .await
            .unwrap();
            assert_eq!(saved, ticks);
        }
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn confirmed_absence_survives_rescan_until_the_same_file_returns(pool: PgPool) {
    let film = Film::new(pool).await;
    assert_eq!(film.import(ABSENT, b"[]").await.unwrap().absent, 1);
    assert!(
        film.choices().await.is_empty(),
        "the absent source is still selectable"
    );
    film.check_retired(None).await;
    film.rescan().await;
    assert!(film.choices().await.is_empty());
    film.check_retired(None).await;
    assert_eq!(film.import(MOVIE, FILE).await.unwrap().linked, 1);
    film.check_original().await;
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_different_file_replaces_the_source_without_inheriting_either_position(pool: PgPool) {
    let film = Film::new(pool).await;
    let mut mono = MKV.to_vec();
    *mono.last_mut().unwrap() = 1;
    fs::write(film.dir.path().join("Amber/New.mkv"), mono).unwrap();
    film.rescan().await;
    let movie =
        br#"[{"id":7,"title":"Amber","path":"/movies/Amber","hasFile":true,"movieFileId":82}]"#;
    let files = br#"[{"id":82,"movieId":7,"relativePath":"New.mkv"}]"#;
    assert_eq!(film.import(movie, files).await.unwrap().linked, 1);
    let choices = film.choices().await;
    assert_eq!(choices.len(), 1, "only the new source should be selectable");
    let replacement = &choices[0];
    assert_eq!(replacement.relative_path, "Amber/New.mkv");
    assert_ne!(replacement.file_id, film.original.file_id);
    assert_ne!(replacement.edition_id, film.original.edition_id);
    film.check_retired(Some(replacement.file_id)).await;
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn omitted_and_incomplete_snapshots_preserve_the_last_confirmed_source(pool: PgPool) {
    let film = Film::new(pool).await;
    assert_eq!(film.import(b"[]", b"[]").await.unwrap(), Report::default());
    film.check_original().await;
    assert_eq!(
        film.import(MOVIE, b"[]").await,
        Err(Error::Response(SnapshotError::Incomplete))
    );
    film.check_original().await;
    assert_eq!(
        film.import(&ABSENT[..ABSENT.len() - 1], b"[]").await,
        Err(Error::Response(SnapshotError::InvalidJson))
    );
    film.check_original().await;
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_an_explicit_confirmation_can_reuse_a_cut_and_its_two_positions(pool: PgPool) {
    let film = Film::new(pool).await;
    let new = "Amber/Quality upgrade.mkv";
    fs::write(film.dir.path().join(new), MKV).unwrap();
    film.rescan().await;
    let movie = br#"[{"id":7,"title":"Amber","path":"/movies/Amber","movieFileId":83}]"#;
    let files = br#"[{"id":83,"movieId":7,"relativePath":"Quality upgrade.mkv"}]"#;
    assert_eq!(film.import(movie, files).await.unwrap().linked, 1);
    let next = film.choices().await.pop().unwrap();
    assert_ne!(next.edition_id, film.original.edition_id);
    film.check_retired(Some(next.file_id)).await;
    let confirm = |actor, file, edition| {
        managed::confirm_cut(&film.pool, actor, film.instance, film.item, file, edition)
    };
    let cut = film.original.edition_id;
    assert_eq!(
        confirm(film.viewers[0].0.actor, next.file_id, cut).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        confirm(film.actor, film.original.file_id, cut).await,
        Err(Error::Conflict)
    );
    let other = catalog::create_item(
        &mut film.pool.acquire().await.unwrap(),
        film.library,
        catalog::Item::Movie,
        "Different movie",
    )
    .await
    .unwrap();
    let unrelated = catalog::edition(
        &mut film.pool.acquire().await.unwrap(),
        other,
        "Different cut",
    )
    .await
    .unwrap();
    assert_eq!(
        confirm(film.actor, next.file_id, unrelated).await,
        Err(Error::Conflict)
    );
    film.check_retired(Some(next.file_id)).await;
    for _ in 0..2 {
        confirm(film.actor, next.file_id, cut).await.unwrap();
        film.import(movie, files).await.unwrap();
        let links = film.choices().await;
        assert_eq!(links.len(), 1);
        assert_eq!((links[0].edition_id, links[0].file_id), (cut, next.file_id));
        for (play, ticks) in film.viewers {
            let page = resume::page(&film.pool, play.actor, &resume::Filter::default())
                .await
                .unwrap();
            assert_eq!(page.total, 1);
            let row = &page.items[0];
            assert_eq!(
                (row.entry.id, row.file_id, row.edition_id),
                (film.item, next.file_id, cut)
            );
            assert_eq!(row.data.position_ticks, ticks);
            let recorded: Uuid =
                sqlx::query_scalar("SELECT file_id FROM playback_sessions WHERE id=$1")
                    .bind(play.play_session_id)
                    .fetch_one(&film.pool)
                    .await
                    .unwrap();
            assert_eq!(recorded, film.original.file_id);
        }
    }
    film.import(ABSENT, b"[]").await.unwrap();
    film.check_retired(None).await;
    film.import(movie, files).await.unwrap();
    assert_eq!(film.choices().await[0].edition_id, cut);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn import_waits_for_a_scan_before_locking_any_sources(pool: PgPool) {
    let film = Film::new(pool).await;
    let mut scan = film.pool.begin().await.unwrap();
    sqlx::query("UPDATE media_roots SET scan_generation=scan_generation+1 WHERE id=$1")
        .bind(film.root)
        .execute(&mut *scan)
        .await
        .unwrap();
    let mut import = std::pin::pin!(film.import(MOVIE, FILE));
    let blocked = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database()
                    AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",
            )
            .fetch_one(&mut *scan)
            .await
            .unwrap()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    });
    tokio::select! {
        result=&mut import=>panic!("an import passed a scan in progress: {result:?}"),
        result=blocked=>result.expect("the import should wait for the media root"),
    }
    sqlx::query("SELECT id FROM media_files WHERE root_id=$1 FOR UPDATE NOWAIT")
        .bind(film.root)
        .fetch_all(&mut *scan)
        .await
        .unwrap();
    scan.commit().await.unwrap();
    assert_eq!(import.await.unwrap().linked, 1);
    film.check_original().await;
}
