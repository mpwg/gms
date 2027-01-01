// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts, catalog,
    library_scan::{LibraryScanError, RootScan, RootStatus, scan_library},
};
use sqlx::PgPool;
use std::{fs, path::Path};
use uuid::Uuid;

// Matroska v4 (RFC 9559), one Opus track.
const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
                  \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
                  \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
                  \xe1\x83\x9f\x81\x02";

async fn setup(pool: &PgPool) -> sqlx::Result<(Uuid, Uuid)> {
    let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Films','movies') RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    Ok((admin, library))
}

async fn register(pool: &PgPool, library: Uuid, path: &Path) -> sqlx::Result<Uuid> {
    fs::create_dir(path)?;
    fs::write(path.join("Amber.mkv"), MKV)?;
    catalog::register_root(&mut *pool.acquire().await?, library, path.to_str().unwrap()).await
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct StoredFile {
    root_id: Uuid,
    id: Uuid,
    relative_path: String,
    available: bool,
}

async fn files(pool: &PgPool) -> sqlx::Result<Vec<StoredFile>> {
    sqlx::query_as(
        "SELECT root_id,id,relative_path,available FROM media_files ORDER BY root_id,relative_path",
    )
    .fetch_all(pool)
    .await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn an_offline_first_root_preserves_its_files_and_allows_the_next_scan(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (admin, library) = setup(&pool).await?;
    let folder = tempfile::tempdir()?;
    let base = folder.path().canonicalize()?;
    let other = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Other','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    register(&pool, other, &base.join("other")).await?;
    let a = base.join("a");
    let b = base.join("b");
    let mut roots = [
        (register(&pool, library, &a).await?, a),
        (register(&pool, library, &b).await?, b),
    ];
    roots.sort_by_key(|(id, _)| *id);
    let [(first, offline), (second, online)] = roots;
    let expected = |status| {
        [
            RootScan {
                root_id: first,
                status,
            },
            RootScan {
                root_id: second,
                status: RootStatus::Scanned,
            },
        ]
    };
    assert_eq!(
        scan_library(&pool, admin, library).await.unwrap(),
        expected(RootStatus::Scanned)
    );
    let original = files(&pool).await?;
    assert_eq!(original.len(), 2);
    assert_eq!(original[0].root_id, first);
    assert_eq!(original[1].root_id, second);

    fs::rename(&offline, base.join("offline"))?;
    fs::write(online.join("Jade.mkv"), MKV)?;
    assert_eq!(
        scan_library(&pool, admin, library).await.unwrap(),
        expected(RootStatus::Unavailable)
    );
    let updated = files(&pool).await?;
    assert_eq!(updated.len(), 3);
    assert_eq!(updated[..2], original);
    assert_eq!(updated[2].root_id, second);
    assert_eq!(updated[2].relative_path, "Jade.mkv");
    assert!(updated.iter().all(|row| row.available));
    fs::rename(base.join("offline"), &offline)?;
    for _ in 0..2 {
        assert_eq!(
            scan_library(&pool, admin, library).await.unwrap(),
            expected(RootStatus::Scanned)
        );
        assert_eq!(files(&pool).await?, updated);
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_an_admin_can_distinguish_empty_from_deleted_libraries(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (admin, library) = setup(&pool).await?;
    let viewer = accounts::create_user(&pool, admin, "Lee", "fixture".into())
        .await
        .unwrap();
    accounts::set_grant(&pool, admin, viewer, library, true)
        .await
        .unwrap();
    assert_eq!(scan_library(&pool, admin, library).await, Ok(vec![]));
    let folder = tempfile::tempdir()?;
    register(&pool, library, &folder.path().canonicalize()?.join("films")).await?;
    assert_eq!(
        scan_library(&pool, viewer, library).await,
        Err(LibraryScanError::Forbidden)
    );
    assert!(files(&pool).await?.is_empty());
    sqlx::query("DELETE FROM libraries WHERE id=$1")
        .bind(library)
        .execute(&pool)
        .await?;
    assert_eq!(
        scan_library(&pool, viewer, library).await,
        Err(LibraryScanError::Forbidden)
    );
    assert_eq!(
        scan_library(&pool, admin, library).await,
        Err(LibraryScanError::NotFound)
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn losing_the_role_at_the_last_commit_withholds_the_report(pool: PgPool) -> sqlx::Result<()> {
    let (admin, library) = setup(&pool).await?;
    let folder = tempfile::tempdir()?;
    register(&pool, library, &folder.path().canonicalize()?.join("films")).await?;
    // Revoke the role at publication without depending on timing or sleeps.
    sqlx::query(
        "CREATE RULE revoke_on_publish AS ON UPDATE TO media_roots
         DO ALSO UPDATE users SET role='user' WHERE role='admin'",
    )
    .execute(&pool)
    .await?;
    let result = scan_library(&pool, admin, library).await;
    assert_eq!(files(&pool).await?.len(), 1);
    assert!(matches!(
        accounts::require_admin(&pool, admin).await,
        Err(accounts::AccountError::Forbidden)
    ));
    assert_eq!(result, Err(LibraryScanError::Forbidden));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn deleting_the_library_during_a_scan_does_not_report_success(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (admin, library) = setup(&pool).await?;
    let folder = tempfile::tempdir()?;
    let path = folder.path().canonicalize()?;
    catalog::register_root(&mut *pool.acquire().await?, library, path.to_str().unwrap()).await?;
    // Defer removal until the scan's writes have completed.
    sqlx::raw_sql(
        "CREATE FUNCTION remove_library() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN DELETE FROM libraries WHERE id=NEW.library_id; RETURN NULL; END $$;
         CREATE CONSTRAINT TRIGGER delete_on_publish AFTER UPDATE ON media_roots
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION remove_library()",
    )
    .execute(&pool)
    .await?;
    let result = scan_library(&pool, admin, library).await;
    let still_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM libraries WHERE id=$1)")
        .bind(library)
        .fetch_one(&pool)
        .await?;
    assert!(!still_exists);
    assert_eq!(result, Err(LibraryScanError::NotFound));
    Ok(())
}
