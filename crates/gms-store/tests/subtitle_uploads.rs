// SPDX-License-Identifier: AGPL-3.0-or-later

//! #94. Jellyfin OpenAPI 12.4.0 DeleteSubtitle identifies a track by item and
//! index alone. A stale request must never target a replacement upload.

use gms_media::subtitle::{Format, Sidecar};
use gms_store::{
    accounts::{self, Role},
    catalog::{self, Item},
    media_segments::Source,
    sessions::{self, Device, Session},
    sources,
    subtitle_uploads::{Error, Upload, insert, list, read, remove},
};
use sqlx::PgPool;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Episode {
    admin: Session,
    library: Uuid,
    season: Uuid,
    item: Uuid,
    edition: Uuid,
    file: Uuid,
}

impl Episode {
    fn source(&self) -> Source {
        Source {
            item: self.item,
            edition: self.edition,
            file: self.file,
        }
    }

    async fn second_episode(&self, pool: &PgPool) -> TestResult<Source> {
        let mut db = pool.acquire().await?;
        let item = catalog::create_item(
            &mut db,
            self.library,
            Item::Episode {
                season_id: self.season,
                number: 2,
            },
            "Second",
        )
        .await?;
        let edition = catalog::edition(&mut db, item, "Standard").await?;
        catalog::link_file(&mut db, edition, self.file).await?;
        Ok(Source {
            item,
            edition,
            file: self.file,
        })
    }
}

async fn login(pool: &PgPool, name: &str) -> TestResult<Session> {
    Ok(sessions::authenticate(
        pool,
        name,
        "example".into(),
        Device {
            id: name,
            name: "Player",
        },
    )
    .await?
    .session)
}

async fn setup(pool: &PgPool) -> TestResult<Episode> {
    accounts::setup_admin(pool, "Owner", "example".into()).await?;
    let admin = login(pool, "Owner").await?;
    let library =
        sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES('Shows','shows') RETURNING id")
            .fetch_one(pool)
            .await?;
    let mut db = pool.acquire().await?;
    let series_id = catalog::create_item(&mut db, library, Item::Series, "Blue").await?;
    let season = catalog::create_item(
        &mut db,
        library,
        Item::Season {
            series_id,
            number: 1,
        },
        "First",
    )
    .await?;
    let item = catalog::create_item(
        &mut db,
        library,
        Item::Episode {
            season_id: season,
            number: 1,
        },
        "Pilot",
    )
    .await?;
    let edition = catalog::edition(&mut db, item, "Standard").await?;
    let root = catalog::register_root(&mut db, library, "/shows").await?;
    let file = sqlx::query_scalar(
        "INSERT INTO media_files(library_id,root_id,relative_path,fs_device,fs_inode,
                                 byte_length,modified_ns)
         VALUES($1,$2,'Blue.mkv',1,2,3,4) RETURNING id",
    )
    .bind(library)
    .bind(root)
    .fetch_one(&mut *db)
    .await?;
    catalog::link_file(&mut db, edition, file).await?;
    Ok(Episode {
        admin,
        library,
        season,
        item,
        edition,
        file,
    })
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn discovered_sidecars_cannot_claim_an_upload_index(pool: PgPool) -> TestResult {
    let e = setup(&pool).await?;
    let claim = sqlx::query(
        "INSERT INTO subtitle_indices(file_id,name,stream_index)
         VALUES ($1,'Blue.de.srt',1073741824)",
    )
    .bind(e.file)
    .execute(&pool)
    .await;
    assert!(
        matches!(claim, Err(sqlx::Error::Database(db)) if db.is_check_violation()),
        "sidecar discovery must stay outside the upload index range"
    );
    let indices = sources::subtitle_indices(
        &pool,
        e.admin.user_id,
        e.item,
        e.file,
        &["Blue.de.srt".into()],
    )
    .await?;
    assert_eq!(indices, [0]);
    Ok(())
}

const TEXT: &[u8] = b"1\n00:00:00,000 --> 00:00:01,000\nGuten Tag\n\n";

fn track() -> Sidecar {
    Sidecar {
        language: Some("de".into()),
        format: Format::Srt,
        forced: true,
        hearing_impaired: false,
        default: false,
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn delete_never_retargets_sidecars_or_another_upload(pool: PgPool) -> TestResult {
    let e = setup(&pool).await?;
    let owner = e.admin.user_id;
    let first = insert(&pool, &e.admin, e.source(), &track(), TEXT).await?;
    let viewer = async |index| read(&pool, owner, e.item, e.file, index).await;
    assert!(first >= 1073741824);
    let metadata = Upload {
        index: first,
        track: track(),
    };
    assert_eq!(
        list(&pool, owner, e.item, e.file).await?,
        std::slice::from_ref(&metadata)
    );
    assert_eq!(viewer(first).await?, Some((metadata, TEXT.to_vec())));
    let names = ["Blue.de.srt".to_owned()];
    let disk = sources::subtitle_indices(&pool, owner, e.item, e.file, &names).await?[0];
    assert_eq!(
        remove(&pool, &e.admin, e.item, disk).await,
        Err(Error::NotFound)
    );
    remove(&pool, &e.admin, e.item, first).await?;
    let second = insert(&pool, &e.admin, e.source(), &track(), TEXT).await?;
    assert_ne!(first, second);
    assert_eq!(
        remove(&pool, &e.admin, e.item, first).await,
        Err(Error::NotFound)
    );
    assert_eq!(viewer(first).await?, None);
    assert!(viewer(second).await?.is_some());
    assert_eq!(
        sources::subtitle_name(&pool, owner, e.item, e.file, disk)
            .await?
            .as_deref(),
        Some("Blue.de.srt")
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn replacing_the_video_never_redirects_reads_uploads_or_deletes(pool: PgPool) -> TestResult {
    let e = setup(&pool).await?;
    let old = insert(&pool, &e.admin, e.source(), &track(), TEXT).await?;
    let replacement = sqlx::query_scalar(
        "INSERT INTO media_files(library_id,root_id,relative_path,fs_device,fs_inode,
                                 byte_length,modified_ns)
         SELECT library_id,root_id,'New.mkv',1,5,6,7 FROM media_files WHERE id=$1 RETURNING id",
    )
    .bind(e.file)
    .fetch_one(&pool)
    .await?;
    catalog::link_file(&mut *pool.acquire().await?, e.edition, replacement).await?;
    assert_eq!(
        insert(&pool, &e.admin, e.source(), &track(), TEXT).await,
        Err(Error::Invalid)
    );
    assert!(
        list(&pool, e.admin.user_id, e.item, replacement)
            .await?
            .is_empty()
    );
    sqlx::query("UPDATE edition_files SET retired=true WHERE edition_id=$1 AND file_id=$2")
        .bind(e.edition)
        .bind(e.file)
        .execute(&pool)
        .await?;
    // The handler opened the original before the replacement was committed.
    assert_eq!(
        insert(&pool, &e.admin, e.source(), &track(), TEXT).await,
        Err(Error::NotFound)
    );
    assert!(
        list(&pool, e.admin.user_id, e.item, replacement)
            .await?
            .is_empty()
    );
    let updated = Source {
        file: replacement,
        ..e.source()
    };
    let new = insert(&pool, &e.admin, updated, &track(), TEXT).await?;
    assert_ne!(old, new);
    for file in [e.file, replacement] {
        assert_eq!(read(&pool, e.admin.user_id, e.item, file, old).await?, None);
    }
    assert_eq!(
        remove(&pool, &e.admin, e.item, old).await,
        Err(Error::NotFound)
    );
    assert!(
        read(&pool, e.admin.user_id, e.item, replacement, new)
            .await?
            .is_some()
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn two_episodes_sharing_a_file_have_independent_tracks(pool: PgPool) -> TestResult {
    let e = setup(&pool).await?;
    let other = e.second_episode(&pool).await?;
    let first = insert(&pool, &e.admin, e.source(), &track(), TEXT).await?;
    let second = insert(&pool, &e.admin, other, &track(), TEXT).await?;
    assert_ne!(first, second);
    assert_eq!(
        read(&pool, e.admin.user_id, other.item, e.file, first).await?,
        None
    );
    assert_eq!(
        remove(&pool, &e.admin, other.item, first).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        list(&pool, e.admin.user_id, other.item, e.file).await?,
        [Upload {
            index: second,
            track: track()
        }]
    );
    assert_eq!(
        list(&pool, e.admin.user_id, e.item, e.file).await?,
        [Upload {
            index: first,
            track: track()
        }]
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn writes_recheck_the_api_login_and_reads_follow_library_grants(pool: PgPool) -> TestResult {
    let e = setup(&pool).await?;
    let owner = e.admin.user_id;
    let index = insert(&pool, &e.admin, e.source(), &track(), TEXT).await?;
    let viewer = accounts::create_user(&pool, owner, "Lee", "example".into()).await?;
    let lee = login(&pool, "Lee").await?;
    accounts::set_grant(&pool, owner, viewer, e.library, true).await?;
    assert!(read(&pool, viewer, e.item, e.file, index).await?.is_some());
    assert_eq!(
        remove(&pool, &lee, e.item, index).await,
        Err(Error::Forbidden)
    );
    accounts::set_grant(&pool, owner, viewer, e.library, false).await?;
    assert!(list(&pool, viewer, e.item, e.file).await?.is_empty());
    assert_eq!(read(&pool, viewer, e.item, e.file, index).await?, None);
    let browser =
        sessions::authenticate_admin(&pool, "Owner", "example".into(), Uuid::new_v4()).await?;
    sessions::revoke(&pool, owner, e.admin.id).await?;
    for actor in [&lee, &browser.session, &e.admin] {
        assert_eq!(
            insert(&pool, actor, e.source(), &track(), TEXT).await,
            Err(Error::Forbidden)
        );
        assert_eq!(
            remove(&pool, actor, e.item, index).await,
            Err(Error::Forbidden)
        );
    }
    assert_eq!(
        list(&pool, owner, e.item, e.file).await?,
        [Upload {
            index,
            track: track()
        }]
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reject_unsupported_metadata_and_invalid_text_before_storing(pool: PgPool) -> TestResult {
    let e = setup(&pool).await?;
    let save = async |track: &Sidecar, bytes: &[u8]| {
        insert(&pool, &e.admin, e.source(), track, bytes).await
    };
    for bad in [
        Sidecar {
            language: None,
            ..track()
        },
        Sidecar {
            language: Some("invalid".into()),
            ..track()
        },
        Sidecar {
            format: Format::Pgs,
            ..track()
        },
        Sidecar {
            default: true,
            ..track()
        },
    ] {
        assert_eq!(save(&bad, TEXT).await, Err(Error::Invalid));
    }
    for bad in [
        b"".as_slice(),
        b"\x00data",
        b"\xff",
        b"\xef\xbb\xbf \n",
        &vec![b'a'; 8 * 1024 * 1024 + 1],
    ] {
        assert_eq!(save(&track(), bad).await, Err(Error::Invalid));
    }
    assert!(
        list(&pool, e.admin.user_id, e.item, e.file)
            .await?
            .is_empty()
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn concurrent_uploads_cannot_exceed_the_limit_and_removal_frees_a_slot(
    pool: PgPool,
) -> TestResult {
    let e = setup(&pool).await?;
    let save = async || insert(&pool, &e.admin, e.source(), &track(), TEXT).await;
    let first = save().await?;
    for _ in 1..63 {
        save().await?;
    }
    // Separate logins on the same account would serialize on the user lock.
    let other = accounts::create_user(&pool, e.admin.user_id, "Alex", "example".into()).await?;
    accounts::set_role(&pool, e.admin.user_id, other, Role::Admin).await?;
    let alex = login(&pool, "Alex").await?;
    let subtitle = track();
    let (a, b) = tokio::join!(save(), insert(&pool, &alex, e.source(), &subtitle, TEXT));
    assert!(matches!(
        (a, b),
        (Ok(_), Err(Error::Invalid)) | (Err(Error::Invalid), Ok(_))
    ));
    remove(&pool, &e.admin, e.item, first).await?;
    save().await?;
    assert_eq!(
        list(&pool, e.admin.user_id, e.item, e.file).await?.len(),
        64
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ambiguous_cut_or_unverified_scan_cannot_expose_an_upload(pool: PgPool) -> TestResult {
    let e = setup(&pool).await?;
    let save = async || insert(&pool, &e.admin, e.source(), &track(), TEXT).await;
    let index = save().await?;
    let hidden = async || -> TestResult {
        assert!(
            list(&pool, e.admin.user_id, e.item, e.file)
                .await?
                .is_empty()
        );
        assert_eq!(
            read(&pool, e.admin.user_id, e.item, e.file, index).await?,
            None
        );
        assert_eq!(
            remove(&pool, &e.admin, e.item, index).await,
            Err(Error::NotFound)
        );
        Ok(())
    };
    sqlx::query("UPDATE media_files SET needs_review=true WHERE id=$1")
        .bind(e.file)
        .execute(&pool)
        .await?;
    hidden().await?;
    assert_eq!(save().await, Err(Error::NotFound));
    let mut db = pool.acquire().await?;
    let cut = catalog::edition(&mut db, e.item, "Other").await?;
    catalog::link_file(&mut db, cut, e.file).await?;
    drop(db);
    hidden().await?;
    assert_eq!(save().await, Err(Error::Invalid));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reassignment_to_another_cut_rejects_an_upload_for_the_old_edition(
    pool: PgPool,
) -> TestResult {
    let e = setup(&pool).await?;
    let old = e.source();
    let mut db = pool.acquire().await?;
    let edition = catalog::edition(&mut db, e.item, "New cut").await?;
    catalog::link_file(&mut db, edition, e.file).await?;
    sqlx::query("UPDATE edition_files SET retired=true WHERE edition_id=$1 AND file_id=$2")
        .bind(old.edition)
        .bind(old.file)
        .execute(&mut *db)
        .await?;
    drop(db);
    assert_eq!(
        insert(&pool, &e.admin, old, &track(), TEXT).await,
        Err(Error::NotFound)
    );
    assert!(
        list(&pool, e.admin.user_id, e.item, e.file)
            .await?
            .is_empty()
    );
    let current = Source { edition, ..old };
    let index = insert(&pool, &e.admin, current, &track(), TEXT).await?;
    assert!(
        read(&pool, e.admin.user_id, e.item, e.file, index)
            .await?
            .is_some()
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn hidden_uploads_still_count_towards_the_shared_file_limit(pool: PgPool) -> TestResult {
    let e = setup(&pool).await?;
    let other = e.second_episode(&pool).await?;
    let first = insert(&pool, &e.admin, e.source(), &track(), TEXT).await?;
    let mut db = pool.acquire().await?;
    let cut = catalog::edition(&mut db, e.item, "Other").await?;
    catalog::link_file(&mut db, cut, e.file).await?;
    drop(db);
    assert!(
        list(&pool, e.admin.user_id, e.item, e.file)
            .await?
            .is_empty()
    );
    let save = async || insert(&pool, &e.admin, other, &track(), TEXT).await;
    for _ in 0..63 {
        save().await?;
    }
    assert_eq!(save().await, Err(Error::Invalid));
    sqlx::query("UPDATE edition_files SET retired=true WHERE edition_id=$1 AND file_id=$2")
        .bind(cut)
        .bind(e.file)
        .execute(&pool)
        .await?;
    remove(&pool, &e.admin, e.item, first).await?;
    save().await?;
    Ok(())
}
