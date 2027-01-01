// SPDX-License-Identifier: AGPL-3.0-or-later

//! #50 T3. Upgrade a GMS 0025 library imported from synthetic Radarr
//! 7.1.2.11103 API v3 movie and moviefile arrays (contracts/arr.md).
//! A withdrawn file must stay managed even when its title and Plex hint match.

use std::fs;

use gms_arr::identify::{Evidence, ReviewReason};
use gms_store::{
    accounts,
    catalog::{self, Item},
    identification::{self, Outcome},
    managed::{self, Service},
    scan::scan_root,
    sources,
};
use sqlx::{PgPool, migrate::Migrator};
use uuid::Uuid;

#[path = "../../../xtask/src/bin/fixtures/h264.rs"]
mod h264;
#[path = "../../../xtask/src/bin/fixtures/mp4.rs"]
mod mp4;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
const FRAMES: u32 = 16;
const INTERVAL_MS: u32 = 125;

static MIGRATIONS: Migrator = sqlx::migrate!();

const BOTH: &[u8] = br#"[
    {"id":7,"title":"Amber","year":2024,"path":"/movies/Amber","movieFileId":81},
    {"id":8,"title":"Blue","year":2025,"path":"/movies/Blue","movieFileId":82}
]"#;
const BOTH_FILES: &[u8] = br#"[
    {"id":81,"movieId":7,"relativePath":"Amber (2024).mp4"},
    {"id":82,"movieId":8,"relativePath":"Blue (2025).mp4"}
]"#;
const WITHDRAWN: &[u8] = br#"[
    {"id":7,"title":"Amber","year":2024,"path":"/movies/Amber","movieFileId":0,"hasFile":false},
    {"id":8,"title":"Blue","year":2025,"path":"/movies/Blue","movieFileId":82}
]"#;
const BLUE_FILE: &[u8] = br#"[{"id":82,"movieId":8,"relativePath":"Blue (2025).mp4"}]"#;

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_preserves_prior_radarr_ownership_without_claiming_unmanaged_files(
    pool: PgPool,
) -> sqlx::Result<()> {
    MIGRATIONS.run_to(25, &pool).await?;
    let admin = accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Films','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().canonicalize()?;
    for (name, luma) in [
        ("Amber/Amber (2024).mp4", 120),
        ("Blue/Blue (2025).mp4", 80),
        ("Other/Clip.mp4", 100),
    ] {
        let file = path.join(name);
        fs::create_dir(file.parent().unwrap())?;
        fs::write(file, mp4::wrap(h264::frames(luma, 120, 128)))?;
    }
    let root = catalog::register_root(&mut *pool.acquire().await?, library, path.to_str().unwrap())
        .await?;
    scan_root(&pool, admin, root).await.unwrap();
    let instance = managed::register(&pool, admin, library, Service::Radarr)
        .await
        .unwrap();
    managed::map_root(&pool, admin, instance, "/movies", root)
        .await
        .unwrap();
    let import = async |movies: &[u8], files: &[u8]| {
        managed::radarr(&pool, admin, instance, movies, files)
            .await
            .unwrap()
    };
    assert_eq!(import(BOTH, BOTH_FILES).await.linked, 2);
    let source = async |remote: i32| {
        sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT item_id,file_id FROM managed_sources
             WHERE instance_id=$1 AND remote_file_id=$2",
        )
        .bind(instance)
        .bind(remote)
        .fetch_one(&pool)
        .await
    };
    let (amber, retired) = source(81).await?;
    let (blue, active) = source(82).await?;
    let loose: Uuid = sqlx::query_scalar(
        "SELECT id FROM media_files WHERE root_id=$1 AND relative_path='Other/Clip.mp4'",
    )
    .bind(root)
    .fetch_one(&pool)
    .await?;
    let other =
        catalog::create_item(&mut *pool.acquire().await?, library, Item::Movie, "Other").await?;
    let choices = async |item| catalog::choices(&mut *pool.acquire().await?, library, item).await;
    let original = choices(amber).await?;
    assert_eq!(original.len(), 1);
    assert_eq!(original[0].relative_path, "Amber/Amber (2024).mp4");
    assert_eq!(original[0].file_id, retired);
    let report = import(WITHDRAWN, BLUE_FILE).await;
    assert_eq!((report.absent, report.linked), (1, 1));
    assert!(choices(amber).await?.is_empty());
    let before = choices(blue).await?;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].relative_path, "Blue/Blue (2025).mp4");
    assert_eq!(before[0].file_id, active);

    MIGRATIONS.run_to(26, &pool).await?;
    let resolve = async |file| identification::resolve(&pool, admin, file).await.unwrap();
    assert_eq!(resolve(retired).await, Outcome::Managed { items: vec![] });
    identification::record_plex(&pool, admin, retired, amber)
        .await
        .unwrap();
    scan_root(&pool, admin, root).await.unwrap();
    assert_eq!(resolve(retired).await, Outcome::Managed { items: vec![] });
    assert!(choices(amber).await?.is_empty());
    assert!(
        sources::available(&pool, admin, amber, Some(retired))
            .await?
            .is_empty()
    );
    assert_eq!(
        resolve(active).await,
        Outcome::Managed { items: vec![blue] }
    );
    assert_eq!(choices(blue).await?, before);

    // Sharing a mapped media root with Radarr does not itself confer ownership.
    assert!(matches!(
        resolve(loose).await,
        Outcome::Review {
            reason: ReviewReason::Missing,
            ..
        }
    ));
    identification::record_plex(&pool, admin, loose, other)
        .await
        .unwrap();
    let Outcome::Assigned {
        item,
        edition,
        evidence: Evidence::Plex,
    } = resolve(loose).await
    else {
        panic!("the previously unmanaged file should be eligible for a Plex match");
    };
    assert_eq!(item, other);
    let assigned = choices(other).await?;
    assert_eq!(assigned.len(), 1);
    assert_eq!(
        (assigned[0].file_id, assigned[0].edition_id),
        (loose, edition)
    );
    Ok(())
}
