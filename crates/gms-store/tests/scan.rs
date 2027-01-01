// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{accounts, catalog, scan::scan_root};
use sqlx::PgPool;
use std::{fs, os::unix::fs::symlink, path::Path};
use tempfile::tempdir;
use uuid::Uuid;

// ISO media movie header, duration 2.5 seconds.
fn mp4() -> Vec<u8> {
    let mut file = b"\0\0\0\x14ftypisom\0\0\0\0isom\0\0\0\x74moov\0\0\0\x6cmvhd".to_vec();
    file.extend([0; 12]);
    file.extend(1_000_u32.to_be_bytes());
    file.extend(2_500_u32.to_be_bytes());
    file.extend([0; 80]);
    file
}

// Matroska v4 with track 1, two-channel Opus.
const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
                  \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
                  \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
                  \xe1\x83\x9f\x81\x02";

async fn setup(pool: &PgPool, root: &Path) -> (Uuid, Uuid, Uuid) {
    let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let library: Uuid = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Films','movies') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let root_id = catalog::register_root(
        &mut pool.acquire().await.unwrap(),
        library,
        root.to_str().unwrap(),
    )
    .await
    .unwrap();
    (admin, library, root_id)
}

async fn files(pool: &PgPool) -> Vec<(Uuid, String)> {
    sqlx::query_as(
        "SELECT id,relative_path FROM media_files WHERE available ORDER BY relative_path",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn repeat_scan_inserts_each_supported_file_and_track_once(pool: PgPool) {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (admin, _, root_id) = setup(&pool, &root).await;
    fs::write(root.join("a.mp4"), mp4()).unwrap();
    fs::write(root.join("b.mkv"), MKV).unwrap();
    fs::write(root.join("c.avi"), b"legacy").unwrap();
    scan_root(&pool, admin, root_id).await.unwrap();
    let saved = files(&pool).await;
    assert_eq!(
        saved
            .iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>(),
        ["a.mp4", "b.mkv"]
    );
    scan_root(&pool, admin, root_id).await.unwrap();
    assert_eq!(files(&pool).await, saved);
    let tracks: Vec<(Uuid, String)> = sqlx::query_as("SELECT file_id,codec FROM tracks")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(tracks, [(saved[1].0, "A_OPUS".to_string())]);
    let channels: Option<i64> = sqlx::query_scalar("SELECT channels FROM tracks WHERE file_id=$1")
        .bind(saved[1].0)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(channels, Some(2));
    assert_eq!(fs::read(root.join("a.mp4")).unwrap(), mp4());
    assert_eq!(fs::read(root.join("b.mkv")).unwrap(), MKV);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn damaged_media_and_links_do_not_hide_healthy_siblings(pool: PgPool) {
    let dir = tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("movies");
    fs::create_dir(&root).unwrap();
    let (admin, _, root_id) = setup(&pool, &root).await;
    fs::write(root.join("a.mkv"), b"incomplete").unwrap();
    fs::write(root.join("b.mp4"), b"\x00\x00\x00\x04ftyp").unwrap();
    fs::write(root.join("z.mkv"), MKV).unwrap();
    fs::write(base.join("outside.mkv"), MKV).unwrap();
    symlink("../outside.mkv", root.join("c.mkv")).unwrap();
    for generation in 1..=2i64 {
        scan_root(&pool, admin, root_id).await.unwrap();
        let visible = files(&pool).await;
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].1, "z.mkv");
        let incident: (i64, i64, i64) = sqlx::query_as(
            "SELECT generation, rejected_containers, symbolic_links
             FROM scan_incidents WHERE root_id=$1",
        )
        .bind(root_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(incident, (generation, 2, 1));
    }
    let saved = files(&pool).await;
    fs::rename(&root, base.join("offline")).unwrap();
    assert!(scan_root(&pool, admin, root_id).await.is_err());
    assert_eq!(files(&pool).await, saved);
    let generations: Vec<i64> = sqlx::query_scalar("SELECT generation FROM scan_incidents")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(generations, [2]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn outside_link_is_skipped_and_unprivileged_scans_are_denied(pool: PgPool) {
    let dir = tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("movies");
    fs::create_dir(&root).unwrap();
    let (admin, _, root_id) = setup(&pool, &root).await;
    fs::write(root.join("local.mkv"), MKV).unwrap();
    fs::write(base.join("private.mkv"), b"invalid outside root").unwrap();
    symlink("../private.mkv", root.join("other.mkv")).unwrap();
    let user = accounts::create_user(&pool, admin, "Lee", "fixture".into())
        .await
        .unwrap();
    assert!(scan_root(&pool, user, root_id).await.is_err());
    assert!(files(&pool).await.is_empty());
    scan_root(&pool, admin, root_id).await.unwrap();
    let actual = files(&pool).await;
    assert_eq!(actual.len(), 1);
    assert_eq!(actual[0].1, "local.mkv");
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn interrupted_scan_keeps_links_and_retries_a_rename(pool: PgPool) {
    let dir = tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("movies");
    fs::create_dir(&root).unwrap();
    let (admin, library, root_id) = setup(&pool, &root).await;
    fs::write(root.join("a.mkv"), MKV).unwrap();
    scan_root(&pool, admin, root_id).await.unwrap();
    let saved = files(&pool).await;
    let mut db = pool.acquire().await.unwrap();
    let movie = catalog::create_item(&mut db, library, catalog::Item::Movie, "Amber")
        .await
        .unwrap();
    let edition = catalog::edition(&mut db, movie, "Original").await.unwrap();
    catalog::link_file(&mut db, edition, saved[0].0)
        .await
        .unwrap();
    drop(db);
    fs::rename(&root, base.join("offline")).unwrap();
    assert!(scan_root(&pool, admin, root_id).await.is_err());
    assert_eq!(files(&pool).await, saved);
    // When a remote mount disappears, an empty mount point can remain.
    fs::create_dir(&root).unwrap();
    assert!(scan_root(&pool, admin, root_id).await.is_err());
    assert_eq!(files(&pool).await, saved);
    fs::remove_dir(&root).unwrap();
    fs::rename(base.join("offline"), &root).unwrap();
    fs::rename(root.join("a.mkv"), root.join("renamed.mkv")).unwrap();
    fs::write(root.join("z.mkv"), b"incomplete").unwrap();
    scan_root(&pool, admin, root_id).await.unwrap();
    assert_eq!(files(&pool).await, [(saved[0].0, "renamed.mkv".to_owned())]);
    fs::remove_file(root.join("z.mkv")).unwrap();
    scan_root(&pool, admin, root_id).await.unwrap();
    let choices = catalog::choices(&mut pool.acquire().await.unwrap(), library, movie)
        .await
        .unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].edition_id, edition);
    assert_eq!(choices[0].file_id, saved[0].0);
    assert_eq!(choices[0].relative_path, "renamed.mkv");
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn replacement_never_inherits_a_cut_and_ambiguous_moves_require_review(pool: PgPool) {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (admin, library, root_id) = setup(&pool, &root).await;
    fs::write(root.join("a.mkv"), MKV).unwrap();
    scan_root(&pool, admin, root_id).await.unwrap();
    let old = files(&pool).await[0].0;
    let mut db = pool.acquire().await.unwrap();
    let movie = catalog::create_item(&mut db, library, catalog::Item::Movie, "Amber")
        .await
        .unwrap();
    let edition = catalog::edition(&mut db, movie, "Original").await.unwrap();
    catalog::link_file(&mut db, edition, old).await.unwrap();
    drop(db);
    fs::write(root.join("other.tmp"), MKV).unwrap();
    fs::rename(root.join("other.tmp"), root.join("a.mkv")).unwrap();
    scan_root(&pool, admin, root_id).await.unwrap();
    let new = files(&pool).await[0].0;
    assert_ne!(old, new);
    let mut db = pool.acquire().await.unwrap();
    assert!(
        catalog::choices(&mut db, library, movie)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT needs_review FROM media_files WHERE id=$1")
            .bind(new)
            .fetch_one(&mut *db)
            .await
            .unwrap()
    );
    drop(db);
    fs::rename(root.join("a.mkv"), root.join("b.mkv")).unwrap();
    fs::hard_link(root.join("b.mkv"), root.join("c.mkv")).unwrap();
    scan_root(&pool, admin, root_id).await.unwrap();
    let found = files(&pool).await;
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|(id, _)| *id != new));
    scan_root(&pool, admin, root_id).await.unwrap();
    assert_eq!(files(&pool).await, found);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn concurrent_subtitle_requests_keep_one_index_per_name_after_embedded_tracks(pool: PgPool) {
    use gms_store::sources::{subtitle_indices, subtitle_name};
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (admin, library, root_id) = setup(&pool, &root).await;
    fs::write(root.join("a.mkv"), MKV).unwrap();
    scan_root(&pool, admin, root_id).await.unwrap();
    let file = files(&pool).await[0].0;
    let mut db = pool.acquire().await.unwrap();
    let movie = catalog::create_item(&mut db, library, catalog::Item::Movie, "River")
        .await
        .unwrap();
    let edition = catalog::edition(&mut db, movie, "Original").await.unwrap();
    catalog::link_file(&mut db, edition, file).await.unwrap();
    drop(db);
    let viewer = accounts::create_pending_user(&pool, admin, "Cam")
        .await
        .unwrap();
    let first = ["a.fr.srt".to_owned(), "a.de.srt".to_owned()];
    let second = ["a.en.vtt".to_owned(), "a.fr.srt".to_owned()];
    assert!(matches!(
        subtitle_indices(&pool, viewer, movie, file, &first).await,
        Err(sqlx::Error::RowNotFound)
    ));
    accounts::set_grant(&pool, admin, viewer, library, true)
        .await
        .unwrap();
    let (left, right) = tokio::try_join!(
        subtitle_indices(&pool, viewer, movie, file, &first),
        subtitle_indices(&pool, admin, movie, file, &second),
    )
    .unwrap();
    assert_eq!(left.len(), 2);
    assert_eq!(right.len(), 2);
    assert_eq!(left[0], right[1]);
    let mut all = [left[0], left[1], right[0]];
    all.sort_unstable();
    assert_eq!(all, [1, 2, 3]);
    assert_eq!(
        subtitle_name(&pool, viewer, movie, file, left[0])
            .await
            .unwrap()
            .as_deref(),
        Some("a.fr.srt")
    );
    assert_eq!(
        subtitle_indices(&pool, admin, movie, file, &first[1..])
            .await
            .unwrap(),
        &left[1..]
    );
    assert!(
        subtitle_indices(&pool, admin, movie, file, &["../else.srt".into()])
            .await
            .is_err()
    );
    assert_eq!(
        subtitle_name(&pool, admin, Uuid::new_v4(), file, left[0])
            .await
            .unwrap(),
        None
    );
    accounts::set_grant(&pool, admin, viewer, library, false)
        .await
        .unwrap();
    assert_eq!(
        subtitle_name(&pool, viewer, movie, file, left[0])
            .await
            .unwrap(),
        None
    );
    fs::remove_file(root.join("a.mkv")).unwrap();
    scan_root(&pool, admin, root_id).await.unwrap();
    assert_eq!(
        subtitle_name(&pool, admin, movie, file, left[0])
            .await
            .unwrap(),
        None
    );
}
