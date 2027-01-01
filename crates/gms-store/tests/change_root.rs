// SPDX-License-Identifier: AGPL-3.0-or-later

//! #82. Only physical directories under synthetic temporary trees.

use gms_store::{
    accounts,
    catalog::{self, Item, RootError, change_root},
    managed::{self, Service, Snapshot},
    managed_lookup,
    scan::scan_root,
    sources,
};
use sqlx::PgPool;
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use uuid::Uuid;

// Minimal Matroska metadata with an Opus track for the scanner.
const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
                  \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
                  \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
                  \xe1\x83\x9f\x81\x02";

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

async fn admin(pool: &PgPool, name: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ($1,'admin',true) RETURNING id",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn library(pool: &PgPool, name: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ($1,'movies') RETURNING id")
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
}

struct Fixture {
    _dir: TempDir,
    actor: Uuid,
    viewer: Uuid,
    library: Uuid,
    root: Uuid,
    original: PathBuf,
    next: PathBuf,
    item: Uuid,
    file: Uuid,
    instance: Uuid,
}

impl Fixture {
    async fn new(pool: &PgPool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let original = base.join("films");
        let next = base.join("films-new");
        fs::create_dir(&original).unwrap();
        fs::create_dir(&next).unwrap();
        fs::write(original.join("one.mkv"), MKV).unwrap();
        let actor = admin(pool, "Robin").await;
        let viewer = accounts::create_pending_user(pool, actor, "Viewer")
            .await
            .unwrap();
        let library = library(pool, "Cinema").await;
        accounts::set_grant(pool, actor, viewer, library, true)
            .await
            .unwrap();
        let root =
            catalog::register_root(&mut pool.acquire().await.unwrap(), library, text(&original))
                .await
                .unwrap();
        scan_root(pool, actor, root).await.unwrap();
        let mut db = pool.acquire().await.unwrap();
        let item = catalog::create_item(&mut db, library, Item::Movie, "One")
            .await
            .unwrap();
        let file = sqlx::query_scalar("SELECT id FROM media_files WHERE root_id=$1")
            .bind(root)
            .fetch_one(&mut *db)
            .await
            .unwrap();
        let edition = catalog::edition(&mut db, item, "Cinema").await.unwrap();
        catalog::link_file(&mut db, edition, file).await.unwrap();
        drop(db);
        let instance = managed::register(pool, actor, library, Service::Radarr)
            .await
            .unwrap();
        managed::map_root(pool, actor, instance, "/remote", root)
            .await
            .unwrap();
        Self {
            _dir: dir,
            actor,
            viewer,
            library,
            root,
            original,
            next,
            item,
            file,
            instance,
        }
    }

    async fn change(&self, pool: &PgPool, path: &str) -> Result<(), RootError> {
        change_root(pool, self.actor, self.library, self.root, 1, path).await
    }

    async fn current(&self, pool: &PgPool) -> (String, i64) {
        sqlx::query_as("SELECT path,scan_generation FROM media_roots WHERE id=$1")
            .bind(self.root)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn visible(&self, pool: &PgPool) -> Vec<Uuid> {
        sources::available(pool, self.viewer, self.item, None)
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect()
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_directories_and_links_leave_the_snapshot_and_manager_unchanged(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let before = managed_lookup::scope(&pool, f.actor, f.instance)
        .await
        .unwrap();
    let alias = f.next.join("alias");
    symlink(&f.original, &alias).unwrap();
    fs::create_dir(f.original.join("child")).unwrap();
    let next = text(&f.next);
    for path in [
        "",
        "/",
        "relative",
        &format!("{next}/."),
        &format!("{next}/../films"),
        &format!("{next}//"),
        &format!("{next}/missing"),
        text(&f.original.join("one.mkv")),
        text(&alias),
        text(&alias.join("child")),
    ] {
        assert_eq!(f.change(&pool, path).await, Err(RootError::Invalid));
    }
    assert_eq!(f.current(&pool).await, (text(&f.original).into(), 1));
    assert_eq!(f.visible(&pool).await, [f.file]);
    assert_eq!(
        managed_lookup::scope(&pool, f.actor, f.instance)
            .await
            .unwrap(),
        before
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn library_grants_do_not_allow_edits_and_a_root_cannot_move_across_libraries(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let other = library(&pool, "Other").await;
    let path = text(&f.next);
    assert_eq!(
        change_root(&pool, f.viewer, f.library, f.root, 1, path).await,
        Err(RootError::Forbidden)
    );
    assert_eq!(
        change_root(&pool, f.actor, other, f.root, 1, path).await,
        Err(RootError::NotFound)
    );
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(f.actor)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(f.change(&pool, path).await, Err(RootError::Forbidden));
    assert_eq!(f.current(&pool).await, (text(&f.original).into(), 1));
    assert_eq!(f.visible(&pool).await, [f.file]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn overlapping_roots_are_refused_in_both_directions_even_for_other_libraries(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let other = library(&pool, "Other").await;
    let occupied = f.next.join("occupied");
    let child = occupied.join("child");
    fs::create_dir_all(&child).unwrap();
    catalog::register_root(&mut pool.acquire().await.unwrap(), other, text(&occupied))
        .await
        .unwrap();
    for path in [&f.next, &occupied, &child] {
        assert_eq!(f.change(&pool, text(path)).await, Err(RootError::Overlap));
    }
    assert_eq!(f.visible(&pool).await, [f.file]);
    let sibling = f.next.join("occupied-secondary");
    fs::create_dir(&sibling).unwrap();
    f.change(&pool, text(&sibling)).await.unwrap();
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn concurrent_edits_cannot_publish_a_pair_of_nested_roots(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let other = library(&pool, "Other").await;
    let second_admin = admin(&pool, "Other operator").await;
    let old = f.next.with_file_name("other");
    let nested = f.next.join("nested");
    fs::create_dir(&old).unwrap();
    fs::create_dir(&nested).unwrap();
    let other_root = catalog::register_root(&mut pool.acquire().await.unwrap(), other, text(&old))
        .await
        .unwrap();
    let results = tokio::join!(
        f.change(&pool, text(&f.next)),
        change_root(&pool, second_admin, other, other_root, 0, text(&nested)),
    );
    assert!(matches!(
        results,
        (Ok(()), Err(RootError::Overlap)) | (Err(RootError::Overlap), Ok(()))
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn changing_directory_rejects_delayed_import_and_cannot_rebind_old_cuts(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    fs::write(f.next.join("one.mkv"), MKV).unwrap();
    fs::hard_link(f.original.join("one.mkv"), f.next.join("copy.mkv")).unwrap();
    let before = managed_lookup::scope(&pool, f.actor, f.instance)
        .await
        .unwrap();
    f.change(&pool, text(&f.next)).await.unwrap();
    assert_eq!(f.current(&pool).await, (text(&f.next).into(), 2));
    assert_eq!(
        f.change(&pool, text(&f.original)).await,
        Err(RootError::Stale)
    );
    assert!(f.visible(&pool).await.is_empty());
    let stale = managed::refresh(
        &pool,
        f.actor,
        f.instance,
        &before,
        Snapshot::Radarr {
            movies: b"[]".to_vec(),
            files: b"[]".to_vec(),
        },
    )
    .await;
    assert_eq!(stale, Err(managed::Error::Conflict));
    assert_eq!(f.current(&pool).await, (text(&f.next).into(), 2));
    scan_root(&pool, f.actor, f.root).await.unwrap();
    assert!(f.visible(&pool).await.is_empty());
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER(WHERE available AND needs_review),
                count(*) FILTER(WHERE NOT available AND id=$2),
                (SELECT count(*) FROM edition_files WHERE file_id=$2)
         FROM media_files WHERE root_id=$1",
    )
    .bind(f.root)
    .bind(f.file)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (2, 1, 1));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn moving_the_same_physical_directory_retains_matches_after_a_rescan(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    f.change(&pool, text(&f.original)).await.unwrap();
    assert_eq!(f.current(&pool).await, (text(&f.original).into(), 1));
    fs::rename(&f.original, &f.next).unwrap();
    fs::create_dir(&f.original).unwrap();
    assert_eq!(
        f.change(&pool, text(&f.original)).await,
        Err(RootError::Stale)
    );
    f.change(&pool, text(&f.next)).await.unwrap();
    scan_root(&pool, f.actor, f.root).await.unwrap();
    assert_eq!(f.visible(&pool).await, [f.file]);
}
