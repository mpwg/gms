// SPDX-License-Identifier: AGPL-3.0-or-later

//! #50. Real scans, synthetic catalog and Jellyfin-style names and NFOs.
//! See contracts/arr.md for the evidence and precedence rules.

use std::fs;

use gms_arr::identify::{Evidence, Hint, ReviewReason};
use gms_store::{
    catalog::{self, ExternalId, Item, ItemKind},
    identification::{self, Error, Outcome},
    scan,
};
use sqlx::PgPool;
use tempfile::TempDir;
use uuid::Uuid;

const MEDIA: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
    \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
    \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
    \xe1\x83\x9f\x81\x02";

struct Library {
    admin: Uuid,
    library: Uuid,
    root: Uuid,
    dir: TempDir,
    file: Uuid,
}

impl Library {
    async fn new(pool: &PgPool, kind: &str, relative: &str) -> Self {
        let admin = sqlx::query_scalar(
            "INSERT INTO users (username,role,enabled)
            VALUES ('Admin','admin',true) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let library = sqlx::query_scalar(
            "INSERT INTO libraries (name,kind)
            VALUES ('Test',$1) RETURNING id",
        )
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, MEDIA).unwrap();
        let root = catalog::register_root(
            &mut pool.acquire().await.unwrap(),
            library,
            dir.path().canonicalize().unwrap().to_str().unwrap(),
        )
        .await
        .unwrap();
        scan::scan_root(pool, admin, root).await.unwrap();
        let file = sqlx::query_scalar("SELECT id FROM media_files WHERE root_id=$1")
            .bind(root)
            .fetch_one(pool)
            .await
            .unwrap();
        Self {
            admin,
            library,
            root,
            dir,
            file,
        }
    }

    async fn movie(&self, pool: &PgPool, year: i32, id: &str) -> Uuid {
        let db = &mut *pool.acquire().await.unwrap();
        let item = catalog::create_item(db, self.library, Item::Movie, "Echo")
            .await
            .unwrap();
        catalog::save_external_id(
            db,
            item,
            ExternalId {
                source: "tmdb",
                instance: "test",
                kind: ItemKind::Movie,
                value: id,
            },
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO premieres(item_id,premiere_at) VALUES ($1,make_timestamptz($2,6,1,1,0,0,'UTC'))")
            .bind(item).bind(year).execute(db).await.unwrap();
        item
    }

    async fn resolve(&self, pool: &PgPool) -> Outcome {
        identification::resolve(pool, self.admin, self.file)
            .await
            .unwrap()
    }

    async fn linked(&self, pool: &PgPool) -> Vec<Uuid> {
        sqlx::query_scalar("SELECT e.item_id FROM editions e JOIN gms_active_files f ON e.id=f.edition_id WHERE f.file_id=$1 ORDER BY e.item_id")
            .bind(self.file).fetch_all(pool).await.unwrap()
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t1_explicit_id_wins_over_the_remake_year_and_rescanning_does_not_duplicate(pool: PgPool) {
    let lib = Library::new(&pool, "movies", "Echo (2025)/Echo [tmdb-53].mkv").await;
    lib.movie(&pool, 2025, "42").await;
    let original = lib.movie(&pool, 1996, "53").await;
    let result = lib.resolve(&pool).await;
    assert!(
        matches!(result,Outcome::Assigned{item,evidence:Evidence::ExplicitId,..} if item==original),
        "{result:?}"
    );
    scan::scan_root(&pool, lib.admin, lib.root).await.unwrap();
    assert_eq!(lib.resolve(&pool).await, result);
    assert_eq!(lib.linked(&pool).await, [original]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t2_ambiguous_pairs_require_confirmation_of_a_current_candidate(pool: PgPool) {
    let lib = Library::new(&pool, "movies", "Echo (2025).mkv").await;
    let first = lib.movie(&pool, 2025, "42").await;
    let other = lib.movie(&pool, 2025, "53").await;
    let unrelated = lib.movie(&pool, 2020, "63").await;
    let mut hints = vec![first, other]
        .into_iter()
        .map(|candidate| Hint {
            candidate,
            evidence: Evidence::TitleYear,
        })
        .collect::<Vec<_>>();
    hints.sort();
    assert_eq!(
        lib.resolve(&pool).await,
        Outcome::Review {
            reason: ReviewReason::Ambiguous,
            hints,
            incomplete: false,
            sidecar: None
        }
    );
    assert_eq!(
        identification::confirm(&pool, lib.admin, lib.file, unrelated).await,
        Err(Error::Invalid)
    );
    assert_eq!(
        identification::confirm(&pool, Uuid::nil(), lib.file, first).await,
        Err(Error::Forbidden)
    );
    assert!(lib.linked(&pool).await.is_empty());
    let resolved = identification::confirm(&pool, lib.admin, lib.file, other)
        .await
        .unwrap();
    assert!(matches!(resolved,Outcome::Assigned{item,evidence:Evidence::Manual,..} if item==other));
    scan::scan_root(&pool, lib.admin, lib.root).await.unwrap();
    assert_eq!(lib.resolve(&pool).await, resolved);
    assert_eq!(lib.linked(&pool).await, [other]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_missing_provider_id_prevents_fallback_and_conflicting_sidecars_go_to_review(
    pool: PgPool,
) {
    let lib = Library::new(&pool, "movies", "Echo (2025) [tmdb-53].mkv").await;
    let title = lib.movie(&pool, 2025, "42").await;
    assert!(matches!(
        lib.resolve(&pool).await,
        Outcome::Review {
            incomplete: true,
            ..
        }
    ));
    assert!(lib.linked(&pool).await.is_empty());
    let original = lib.movie(&pool, 1996, "53").await;
    let sidecar = lib.dir.path().join("Echo (2025) [tmdb-53].nfo");
    fs::write(&sidecar, "<movie><tmdbid>42</tmdbid></movie>").unwrap();
    let result = lib.resolve(&pool).await;
    let Outcome::Review {
        reason: ReviewReason::Conflict,
        hints,
        ..
    } = result
    else {
        panic!("{result:?}")
    };
    assert!(hints.contains(&Hint {
        candidate: title,
        evidence: Evidence::Nfo
    }));
    assert!(hints.contains(&Hint {
        candidate: original,
        evidence: Evidence::ExplicitId
    }));
    assert!(lib.linked(&pool).await.is_empty());
    fs::write(&sidecar, "<movie><tmdbid>53</tmdbid></movie>").unwrap();
    assert!(matches!(lib.resolve(&pool).await,Outcome::Assigned{item,..} if item==original));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_changed_file_needs_a_new_scan_and_a_new_review(pool: PgPool) {
    let lib = Library::new(&pool, "movies", "Echo (2025).mkv").await;
    let movie = lib.movie(&pool, 2025, "42").await;
    assert_eq!(
        identification::resolve(&pool, Uuid::nil(), lib.file).await,
        Err(Error::Forbidden)
    );
    fs::write(lib.dir.path().join("Echo (2025).mkv"), b"different").unwrap();
    assert_eq!(
        identification::resolve(&pool, lib.admin, lib.file).await,
        Err(Error::Stale)
    );
    assert_eq!(
        identification::confirm(&pool, lib.admin, lib.file, movie).await,
        Err(Error::Stale)
    );
    assert!(lib.linked(&pool).await.is_empty());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_series_identifier_only_assigns_an_unambiguous_episode(pool: PgPool) {
    let lib = Library::new(&pool, "shows", "Echo/Season 01/Echo S01E02.mkv").await;
    fs::write(
        lib.dir.path().join("Echo/tvshow.nfo"),
        "<tvshow><tvdbid>43</tvdbid></tvshow>",
    )
    .unwrap();
    let mut db = pool.acquire().await.unwrap();
    let series = catalog::create_item(&mut db, lib.library, Item::Series, "Echo")
        .await
        .unwrap();
    catalog::save_external_id(
        &mut db,
        series,
        ExternalId {
            kind: ItemKind::Series,
            source: "tvdb",
            instance: "test",
            value: "43",
        },
    )
    .await
    .unwrap();
    let season_id = catalog::create_item(
        &mut db,
        lib.library,
        Item::Season {
            series_id: series,
            number: 1,
        },
        "One",
    )
    .await
    .unwrap();
    let create = |number| Item::Episode { season_id, number };
    catalog::create_item(&mut db, lib.library, create(1), "Opener")
        .await
        .unwrap();
    let second = catalog::create_item(&mut db, lib.library, create(2), "Second")
        .await
        .unwrap();
    drop(db);
    assert!(
        matches!(lib.resolve(&pool).await,Outcome::Assigned{item,evidence:Evidence::Nfo,..} if item==second)
    );
    let source = lib.dir.path().join("Echo/Season 01/Echo S01E02.mkv");
    fs::rename(&source, source.with_file_name("Echo S01E02-E03.mkv")).unwrap();
    scan::scan_root(&pool, lib.admin, lib.root).await.unwrap();
    assert!(matches!(
        lib.resolve(&pool).await,
        Outcome::Review {
            incomplete: true,
            ..
        }
    ));
    assert!(lib.linked(&pool).await.is_empty());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn an_existing_automatic_link_pauses_on_conflict_until_a_candidate_is_confirmed(
    pool: PgPool,
) {
    let lib = Library::new(&pool, "movies", "Echo [tmdb-53].mkv").await;
    let original = lib.movie(&pool, 1996, "53").await;
    let other = lib.movie(&pool, 2020, "42").await;
    assert!(matches!(lib.resolve(&pool).await,Outcome::Assigned{item,..} if item==original));
    assert_eq!(
        identification::record_plex(&pool, Uuid::nil(), lib.file, other).await,
        Err(Error::Forbidden)
    );
    for _ in 0..2 {
        identification::record_plex(&pool, lib.admin, lib.file, other)
            .await
            .unwrap();
    }
    assert!(matches!(
        lib.resolve(&pool).await,
        Outcome::Review {
            reason: ReviewReason::Conflict,
            ..
        }
    ));
    assert!(lib.linked(&pool).await.is_empty());
    let resolved = identification::confirm(&pool, lib.admin, lib.file, other)
        .await
        .unwrap();
    assert_eq!(lib.resolve(&pool).await, resolved);
    assert_eq!(lib.linked(&pool).await, [other]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn review_pages_identify_files_once_and_explain_broken_metadata(pool: PgPool) {
    let lib = Library::new(&pool, "movies", "Echo (2025).mkv").await;
    let first = lib.movie(&pool, 2025, "42").await;
    let second = lib.movie(&pool, 2025, "53").await;
    fs::write(lib.dir.path().join("Bad.mkv"), MEDIA).unwrap();
    fs::write(lib.dir.path().join("Bad.nfo"), "<movie>").unwrap();
    fs::write(lib.dir.path().join("Clear [tmdb-53].mkv"), MEDIA).unwrap();
    scan::scan_root(&pool, lib.admin, lib.root).await.unwrap();
    let mut after = None;
    let mut seen = Vec::new();
    for index in 0..3 {
        let mut page = identification::page(&pool, lib.admin, after, 1)
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        let entry = page.items.pop().unwrap();
        assert_eq!(entry.library_id, lib.library);
        assert!(after.is_none_or(|id| id < entry.file_id));
        match entry.relative_path.as_str() {
            "Bad.mkv" => assert!(matches!(
                entry.result,
                Ok(Outcome::Review {
                    sidecar: Some(gms_store::sidecars::Error::InvalidDocument),
                    incomplete: true,
                    ..
                })
            )),
            "Echo (2025).mkv" => {
                assert_eq!(entry.names.len(), 2);
                for id in [first, second] {
                    assert_eq!(entry.names[&id], "Echo");
                }
                assert!(matches!(
                    entry.result,
                    Ok(Outcome::Review {
                        reason: ReviewReason::Ambiguous,
                        ..
                    })
                ));
            }
            "Clear [tmdb-53].mkv" => {
                assert!(matches!(entry.result,Ok(Outcome::Assigned{item,..}) if item==second))
            }
            _ => panic!("unexpected file"),
        }
        seen.push(entry.file_id);
        assert_eq!(page.next, (index != 2).then_some(entry.file_id));
        after = page.next;
    }
    assert!(seen.contains(&lib.file));
    for size in [0, 101] {
        assert_eq!(
            identification::page(&pool, lib.admin, None, size)
                .await
                .unwrap_err(),
            Error::Invalid
        );
    }
    assert_eq!(
        identification::page(&pool, Uuid::nil(), None, 25)
            .await
            .unwrap_err(),
        Error::Forbidden
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_disappearing_source_is_stale_when_a_confirmation_was_already_being_checked(
    pool: PgPool,
) {
    let lib = Library::new(&pool, "movies", "Echo (2025).mkv").await;
    let item = lib.movie(&pool, 2025, "42").await;
    let mut scan = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM media_roots WHERE id=$1 FOR NO KEY UPDATE",
    )
    .bind(lib.root)
    .fetch_one(&mut *scan)
    .await
    .unwrap();
    let other = pool.clone();
    let task =
        tokio::spawn(
            async move { identification::confirm(&other, lib.admin, lib.file, item).await },
        );
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database()
             AND $1=ANY(pg_blocking_pids(pid)))",
        )
        .bind(pid)
        .fetch_one(&pool)
        .await
        .unwrap()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("confirmation checked the media and reached the scan lock");
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(lib.file)
        .execute(&mut *scan)
        .await
        .unwrap();
    sqlx::query("UPDATE media_roots SET scan_generation=scan_generation+1 WHERE id=$1")
        .bind(lib.root)
        .execute(&mut *scan)
        .await
        .unwrap();
    scan.commit().await.unwrap();
    assert_eq!(task.await.unwrap(), Err(Error::Stale));
    assert!(lib.linked(&pool).await.is_empty());
}
