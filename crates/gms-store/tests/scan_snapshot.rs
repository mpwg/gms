// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{catalog, scan::scan_root, sources};
use sqlx::{PgPool, migrate::Migrator};
use uuid::Uuid;

static MIGRATIONS: Migrator = sqlx::migrate!();

async fn setup(pool: &PgPool, path: &str) -> sqlx::Result<(Uuid, Uuid, Uuid)> {
    let admin = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ('Robin','admin',true) RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Movies','movies') RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    let root = catalog::register_root(&mut *pool.acquire().await?, library, path).await?;
    Ok((admin, library, root))
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn file_identity_must_be_complete_or_absent_even_with_a_duration(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (_, library, root) = setup(&pool, "/movies").await?;
    let id = Uuid::from_u128(1);
    catalog::save_file(&mut *pool.acquire().await?, library, root, id, "Amber.mkv").await?;
    for fields in 0..16 {
        let result = sqlx::query(
            "UPDATE media_files SET fs_device=$2, fs_inode=$3, byte_length=$4, modified_ns=$5,
                    duration_ns=2000000000 WHERE id=$1",
        )
        .bind(id)
        .bind((fields & 1 != 0).then_some(11_i64))
        .bind((fields & 2 != 0).then_some(22_i64))
        .bind((fields & 4 != 0).then_some(33_i64))
        .bind((fields & 8 != 0).then_some(44_i64))
        .execute(&pool)
        .await;
        if matches!(fields, 0 | 15) {
            assert_eq!(result?.rows_affected(), 1);
        } else {
            assert!(
                result
                    .unwrap_err()
                    .as_database_error()
                    .unwrap()
                    .is_check_violation(),
                "fields {fields:04b}"
            );
        }
    }
    Ok(())
}

// Matroska v4 with track 1, two-channel Opus.
const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
                  \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
                  \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
                  \xe1\x83\x9f\x81\x02";

// Write a version 10 snapshot with the schema from that revision. The current
// scanner may require columns introduced after the snapshot under test.
async fn version_ten_scan(
    pool: &PgPool,
    library: Uuid,
    root: Uuid,
    dir: &std::path::Path,
) -> sqlx::Result<()> {
    use std::{os::unix::fs::MetadataExt, time::UNIX_EPOCH};
    let node = dir.metadata().unwrap();
    sqlx::query("UPDATE media_roots SET fs_device=$1,fs_inode=$2,scan_generation=1 WHERE id=$3")
        .bind(node.dev() as i64)
        .bind(node.ino() as i64)
        .bind(root)
        .execute(pool)
        .await?;
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let file = entry.metadata().unwrap();
        let modified = file.modified().unwrap().duration_since(UNIX_EPOCH).unwrap();
        sqlx::query(
            "WITH legacy AS (
                INSERT INTO media_files(library_id,root_id,relative_path,fs_device,fs_inode,
                                        byte_length,modified_ns) VALUES ($1,$2,$3,$4,$5,$6,$7)
                RETURNING id
             ) INSERT INTO tracks(file_id,number,kind,codec) SELECT id,1,'audio','A_OPUS' FROM legacy"
        )
        .bind(library).bind(root).bind(entry.file_name().to_str().unwrap())
        .bind(file.dev() as i64).bind(file.ino() as i64)
        .bind(i64::try_from(file.len()).unwrap()).bind(i64::try_from(modified.as_nanos()).unwrap())
        .execute(pool).await?;
    }
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_retires_partial_files_without_reassigning_their_tracks_or_cuts(
    pool: PgPool,
) -> sqlx::Result<()> {
    MIGRATIONS.run_to(10, &pool).await?;
    let folder = tempfile::tempdir().unwrap();
    let directory = folder.path().canonicalize().unwrap();
    let (admin, library, root) = setup(&pool, directory.to_str().unwrap()).await?;
    for name in ["a.mkv", "b.mkv"] {
        std::fs::write(directory.join(name), MKV).unwrap();
    }
    version_ten_scan(&pool, library, root, &directory).await?;
    let files: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM media_files ORDER BY relative_path")
        .fetch_all(&pool)
        .await?;
    let (partial, intact) = (files[0], files[1]);
    let mut db = pool.acquire().await?;
    let movie = catalog::create_item(&mut db, library, catalog::Item::Movie, "Amber").await?;
    let cut = catalog::edition(&mut db, movie, "Original").await?;
    for id in files {
        catalog::link_file(&mut db, cut, id).await?;
    }
    catalog::save_file(&mut db, library, root, Uuid::from_u128(3), "unscanned.mkv").await?;
    drop(db);
    sqlx::query("UPDATE media_files SET modified_ns=NULL, duration_ns=123 WHERE id=$1")
        .bind(partial)
        .execute(&pool)
        .await?;

    MIGRATIONS.run(&pool).await?;
    let visible: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM media_files WHERE available ORDER BY relative_path")
            .fetch_all(&pool)
            .await?;
    assert_eq!(visible, [intact, Uuid::from_u128(3)]);
    let choices = sources::available(&pool, admin, movie, None).await?;
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].id, intact);
    scan_root(&pool, admin, root).await.unwrap();
    let retired: (bool, bool, i64, String, Uuid) = sqlx::query_as(
        "SELECT f.available, f.needs_review, f.duration_ns, t.codec, ef.edition_id
         FROM media_files f JOIN tracks t ON t.file_id=f.id
         JOIN edition_files ef ON ef.file_id=f.id WHERE f.id=$1",
    )
    .bind(partial)
    .fetch_one(&pool)
    .await?;
    assert_eq!(retired, (false, true, 123, "A_OPUS".to_string(), cut));
    let replacement: Uuid = sqlx::query_scalar(
        "SELECT id FROM media_files WHERE relative_path='a.mkv' AND available AND needs_review",
    )
    .fetch_one(&pool)
    .await?;
    assert_ne!(replacement, partial);
    let choices = sources::available(&pool, admin, movie, None).await?;
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].id, intact);
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn partial_root_identity_requires_a_rescan_before_reuse(pool: PgPool) -> sqlx::Result<()> {
    MIGRATIONS.run_to(10, &pool).await?;
    let folder = tempfile::tempdir().unwrap();
    let directory = folder.path().canonicalize().unwrap();
    let (admin, library, root) = setup(&pool, directory.to_str().unwrap()).await?;
    std::fs::write(directory.join("a.mkv"), MKV).unwrap();
    version_ten_scan(&pool, library, root, &directory).await?;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM media_files")
        .fetch_one(&pool)
        .await?;
    sqlx::query("UPDATE media_roots SET fs_inode=NULL WHERE id=$1")
        .bind(root)
        .execute(&pool)
        .await?;
    MIGRATIONS.run(&pool).await?;
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT available FROM media_files WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?
    );
    scan_root(&pool, admin, root).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM media_files WHERE available")
            .fetch_one(&pool)
            .await?,
        id
    );
    for query in [
        "UPDATE media_roots SET fs_inode=NULL",
        "UPDATE media_roots SET fs_device=NULL",
    ] {
        let err = sqlx::query(query).execute(&pool).await.unwrap_err();
        assert!(err.as_database_error().unwrap().is_check_violation());
    }
    Ok(())
}
