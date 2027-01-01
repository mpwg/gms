// SPDX-License-Identifier: AGPL-3.0-or-later

//! Synthetic API v3 responses. See contracts/arr.md for the pinned schemas.

use std::{fs, path::Path};

use gms_store::{
    catalog::{self, ExternalId, ItemKind},
    managed::{self, Report, Service},
    scan::scan_root,
};
use sqlx::PgPool;
use uuid::Uuid;

const MOVIES: &[u8] = br#"[{"id":7,"title":"Amber","path":"/movies/Amber","movieFileId":7}]"#;
const FILES: &[u8] = br#"[{"id":7,"movieId":7,"relativePath":"Blue.mkv"}]"#;

// Matroska v4 with track 1, two-channel Opus.
const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
                  \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
                  \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
                  \xe1\x83\x9f\x81\x02";

async fn setup(pool: &PgPool, kind: &str) -> (Uuid, Uuid) {
    let actor = sqlx::query_scalar(
        "INSERT INTO users (username,role,enabled) VALUES ('Operator','admin',true) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let library =
        sqlx::query_scalar("INSERT INTO libraries (name,kind) VALUES ('Example',$1) RETURNING id")
            .bind(kind)
            .fetch_one(pool)
            .await
            .unwrap();
    (actor, library)
}

async fn root(pool: &PgPool, actor: Uuid, library: Uuid, dir: &Path, path: &str) -> Uuid {
    let file = dir.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, MKV).unwrap();
    let id = catalog::register_root(
        &mut pool.acquire().await.unwrap(),
        library,
        dir.canonicalize().unwrap().to_str().unwrap(),
    )
    .await
    .unwrap();
    scan_root(pool, actor, id).await.unwrap();
    id
}

async fn item(pool: &PgPool, library: Uuid, instance: Uuid, kind: ItemKind, value: &str) -> Uuid {
    catalog::find_item(
        &mut pool.acquire().await.unwrap(),
        library,
        ExternalId {
            source: if kind == ItemKind::Movie {
                "radarr"
            } else {
                "sonarr"
            },
            instance: &instance.simple().to_string(),
            kind,
            value,
        },
    )
    .await
    .unwrap()
    .expect("item assigned by its service ID")
}

async fn choices(pool: &PgPool, library: Uuid, item: Uuid) -> Vec<catalog::Choice> {
    catalog::choices(&mut pool.acquire().await.unwrap(), library, item)
        .await
        .unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn two_radarr_notifications_link_one_scanned_file_despite_a_misleading_name(pool: PgPool) {
    let (actor, library) = setup(&pool, "movies").await;
    let dir = tempfile::tempdir().unwrap();
    let root_id = root(&pool, actor, library, dir.path(), "Amber/Blue.mkv").await;
    let instance = managed::register(&pool, actor, library, Service::Radarr)
        .await
        .unwrap();
    let same = dir.path().canonicalize().unwrap();
    let remote = same.to_str().unwrap();
    let movies = std::str::from_utf8(MOVIES)
        .unwrap()
        .replace("/movies", remote);
    managed::map_root(&pool, actor, instance, remote, root_id)
        .await
        .unwrap();
    let mut previous = None;
    for _ in 0..2 {
        let report = managed::radarr(&pool, actor, instance, movies.as_bytes(), FILES)
            .await
            .unwrap();
        assert_eq!(
            report,
            Report {
                linked: 1,
                ..Report::default()
            }
        );
        let id = item(&pool, library, instance, ItemKind::Movie, "7").await;
        let sources = choices(&pool, library, id).await;
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].root_id, root_id);
        assert_eq!(sources[0].relative_path, "Amber/Blue.mkv");
        let current = (id, sources[0].edition_id, sources[0].file_id);
        assert_eq!(*previous.get_or_insert(current), current);
    }
    let titles: Vec<String> = sqlx::query_scalar("SELECT name FROM items")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(titles, ["Amber"]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn identical_ids_and_basenames_are_local_to_each_mapped_instance(pool: PgPool) {
    let (actor, library) = setup(&pool, "movies").await;
    let dir = tempfile::tempdir().unwrap();
    let mut ids = Vec::new();
    for label in ["East", "West"] {
        let local = dir.path().join(label);
        let root_id = root(&pool, actor, library, &local, "Amber/Blue.mkv").await;
        let instance = managed::register(&pool, actor, library, Service::Radarr)
            .await
            .unwrap();
        let data = std::str::from_utf8(MOVIES)
            .unwrap()
            .replace(r#""Amber""#, &format!(r#""{label}""#));
        let sync = || managed::radarr(&pool, actor, instance, data.as_bytes(), FILES);
        assert_eq!(
            sync().await.unwrap(),
            Report {
                unresolved: 1,
                ..Report::default()
            }
        );
        let movie = item(&pool, library, instance, ItemKind::Movie, "7").await;
        assert!(choices(&pool, library, movie).await.is_empty());
        managed::map_root(&pool, actor, instance, "/movies", root_id)
            .await
            .unwrap();
        assert_eq!(sync().await.unwrap().linked, 1);
        let available = choices(&pool, library, movie).await;
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].root_id, root_id);
        ids.push((movie, available[0].file_id));
    }
    assert_ne!(ids[0].0, ids[1].0);
    assert_ne!(ids[0].1, ids[1].1);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_enabled_admins_may_map_scanned_roots_in_the_correct_library(pool: PgPool) {
    use managed::Error;
    let (actor, library) = setup(&pool, "movies").await;
    let user = sqlx::query_scalar(
        "INSERT INTO users (username,enabled) VALUES ('Viewer',true) RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let other = sqlx::query_scalar(
        "INSERT INTO libraries (name,kind) VALUES ('Other','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut db = pool.acquire().await.unwrap();
    let local = catalog::register_root(&mut db, library, "/first")
        .await
        .unwrap();
    let outside = catalog::register_root(&mut db, other, "/second")
        .await
        .unwrap();
    let alternative = catalog::register_root(&mut db, library, "/third")
        .await
        .unwrap();
    assert_eq!(
        managed::register(&pool, user, library, Service::Radarr).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        managed::register(&pool, actor, library, Service::Sonarr).await,
        Err(Error::Invalid)
    );
    let instance = managed::register(&pool, actor, library, Service::Radarr)
        .await
        .unwrap();
    let map = |by, remote, root| managed::map_root(&pool, by, instance, remote, root);
    assert_eq!(map(user, "/movies", local).await, Err(Error::Forbidden));
    assert_eq!(map(actor, "/movies", outside).await, Err(Error::Invalid));
    for path in ["/", "/other/../movies", "/movies//temp"] {
        assert_eq!(map(actor, path, local).await, Err(Error::Invalid));
    }
    map(actor, "/movies", local).await.unwrap();
    map(actor, "/movies", local).await.unwrap();
    assert_eq!(
        map(actor, "/movies", alternative).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        map(actor, "/movies/private", alternative).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        managed::radarr(&pool, user, instance, MOVIES, FILES).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        managed::sonarr(&pool, actor, instance, b"[]", b"[]", b"[]").await,
        Err(Error::Invalid)
    );
    catalog::save_file(&mut db, library, local, Uuid::new_v4(), "Amber/Blue.mkv")
        .await
        .unwrap();
    assert_eq!(
        managed::radarr(&pool, actor, instance, MOVIES, FILES)
            .await
            .unwrap()
            .unresolved,
        1
    );
}
