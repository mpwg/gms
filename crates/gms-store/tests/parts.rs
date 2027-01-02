// SPDX-License-Identifier: AGPL-3.0-or-later

//! #92. GET /Videos/{id}/AdditionalParts on unmodified Jellyfin 12.4.0
//! returned two ordered files, both named Beacon, for a three-part film.

use gms_store::{
    accounts,
    catalog::{self, Item},
    parts::{Error, Part, Primary, list, replace, resolve},
    sources,
};
use sqlx::PgPool;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

// Neither path nor file ID order matches the imported sequence.
const FIRST: Uuid = Uuid::from_u128(30);
const SECOND: Uuid = Uuid::from_u128(20);
const THIRD: Uuid = Uuid::from_u128(10);

struct Movie {
    admin: Uuid,
    viewer: Uuid,
    library: Uuid,
    item: Uuid,
    edition: Uuid,
}

impl Movie {
    fn primary(&self) -> Primary {
        Primary {
            item: self.item,
            edition: self.edition,
            file: FIRST,
        }
    }

    async fn assert_playback(
        &self,
        pool: &PgPool,
        primary: &[Uuid],
        continuations: Option<Vec<Part>>,
        third: &[Uuid],
    ) -> TestResult {
        let files = async |requested| {
            sources::available(pool, self.viewer, self.item, requested)
                .await
                .map(|rows| rows.into_iter().map(|source| source.id).collect::<Vec<_>>())
        };
        assert_eq!(files(None).await?, primary);
        assert_eq!(files(Some(THIRD)).await?, third);
        assert_eq!(list(pool, self.viewer, self.item).await?, continuations);
        Ok(())
    }
}

fn part(file: Uuid) -> Part {
    Part {
        file,
        name: "Beacon".into(),
    }
}

async fn setup(pool: &PgPool) -> TestResult<Movie> {
    setup_with_extra_files(pool, &[]).await
}

async fn setup_with_extra_files(pool: &PgPool, extra: &[(Uuid, &str, i64)]) -> TestResult<Movie> {
    let (admin, library) = sqlx::query_as(
        "WITH owner AS (
             INSERT INTO users(username,role,enabled) VALUES('Robin','admin',true) RETURNING id
         ), folder AS (
             INSERT INTO libraries(name,kind) VALUES('Cinema','movies') RETURNING id
         ) SELECT owner.id,folder.id FROM owner,folder",
    )
    .fetch_one(pool)
    .await?;
    let viewer = accounts::create_pending_user(pool, admin, "Lee").await?;
    accounts::set_grant(pool, admin, viewer, library, true).await?;
    let mut db = pool.acquire().await?;
    let item = catalog::create_item(&mut db, library, Item::Movie, "Beacon").await?;
    let edition = catalog::edition(&mut db, item, "Standard").await?;
    let root = catalog::register_root(&mut db, library, "/movies").await?;
    for (file, path, inode) in [
        (FIRST, "Z.mp4", 1_i64),
        (SECOND, "B.mkv", 2),
        (THIRD, "A.mp4", 3),
    ]
    .into_iter()
    .chain(extra.iter().copied())
    {
        sqlx::query(
            "INSERT INTO media_files(id,library_id,root_id,relative_path,fs_device,fs_inode,
                                     byte_length,modified_ns) VALUES($1,$2,$3,$4,1,$5,20,1)",
        )
        .bind(file)
        .bind(library)
        .bind(root)
        .bind(path)
        .bind(inode)
        .execute(&mut *db)
        .await?;
        catalog::link_file(&mut db, edition, file).await?;
    }
    Ok(Movie {
        admin,
        viewer,
        library,
        item,
        edition,
    })
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn mappings_live_only_as_long_as_both_edition_links(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    replace(&pool, m.admin, m.primary(), &[part(SECOND), part(THIRD)]).await?;
    for (file, remaining) in [(SECOND, vec![THIRD]), (FIRST, vec![])] {
        sqlx::query("DELETE FROM edition_files WHERE file_id=$1")
            .bind(file)
            .execute(&pool)
            .await?;
        let files = sqlx::query_scalar::<_, Uuid>("SELECT file_id FROM gms_additional_parts")
            .fetch_all(&pool)
            .await?;
        assert_eq!(files, remaining);
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ordered_parts_resolve_only_for_current_readers(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    let read = async || list(&pool, m.viewer, m.item).await;
    assert_eq!(read().await?, Some(vec![]));
    assert_eq!(list(&pool, m.viewer, Uuid::nil()).await?, None);
    let save = async |actor, parts: &[Part]| replace(&pool, actor, m.primary(), parts).await;
    save(m.admin, &[part(SECOND), part(THIRD)]).await?;
    assert_eq!(save(m.viewer, &[]).await, Err(Error::Forbidden));
    assert_eq!(read().await?, Some(vec![part(SECOND), part(THIRD)]));
    assert_eq!(resolve(&pool, m.viewer, FIRST).await?, None);
    assert_eq!(resolve(&pool, m.viewer, THIRD).await?, Some(m.item));
    let renamed = Part {
        file: THIRD,
        name: "Second reel".into(),
    };
    save(m.admin, &[renamed.clone(), part(SECOND)]).await?;
    assert_eq!(read().await?, Some(vec![renamed, part(SECOND)]));
    accounts::set_grant(&pool, m.admin, m.viewer, m.library, false).await?;
    assert_eq!(read().await?, None);
    assert_eq!(resolve(&pool, m.viewer, THIRD).await?, None);
    save(m.admin, &[]).await?;
    assert_eq!(list(&pool, m.admin, m.item).await?, Some(vec![]));
    assert_eq!(resolve(&pool, m.admin, SECOND).await?, None);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_replacements_leave_the_existing_sequence_intact(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    let primary = m.primary();
    let save = async |source, parts: &[Part]| replace(&pool, m.admin, source, parts).await;
    save(primary, &[part(SECOND), part(THIRD)]).await?;
    for bad in [
        part(FIRST),
        part(THIRD),
        part(Uuid::nil()),
        Part {
            name: "\t".into(),
            ..part(SECOND)
        },
    ] {
        let sequence = [part(THIRD), bad];
        assert_eq!(
            save(primary, &sequence).await,
            Err(Error::Invalid),
            "{sequence:?}"
        );
    }
    for wrong in [
        Primary {
            item: Uuid::nil(),
            ..primary
        },
        Primary {
            edition: Uuid::nil(),
            ..primary
        },
        Primary {
            file: SECOND,
            ..primary
        },
    ] {
        assert_eq!(
            save(wrong, &[part(FIRST)]).await,
            Err(Error::Invalid),
            "{wrong:?}"
        );
    }
    assert_eq!(
        list(&pool, m.viewer, m.item).await?,
        Some(vec![part(SECOND), part(THIRD)])
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn stop_at_the_first_missing_part_even_if_later_files_are_available(
    pool: PgPool,
) -> TestResult {
    let m = setup(&pool).await?;
    let save = async || replace(&pool, m.admin, m.primary(), &[part(SECOND), part(THIRD)]).await;
    save().await?;
    let read = async || list(&pool, m.viewer, m.item).await;
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(THIRD)
        .execute(&pool)
        .await?;
    assert_eq!(read().await?, Some(vec![part(SECOND)]));
    assert_eq!(save().await, Err(Error::Invalid));
    for change in [
        "UPDATE media_files SET available=true,needs_review=(id=$1)",
        "UPDATE media_files SET needs_review=false,relative_path='B.avi' WHERE id=$1",
        "UPDATE media_files SET relative_path='B.mkv',fs_device=NULL,fs_inode=NULL,
                                byte_length=NULL,modified_ns=NULL WHERE id=$1",
        "UPDATE media_files SET fs_device=1,fs_inode=2,byte_length=20,modified_ns=1,
                                available=false WHERE id=$1",
    ] {
        sqlx::query(change).bind(SECOND).execute(&pool).await?;
        assert_eq!(read().await?, Some(vec![]), "{change}");
        assert_eq!(resolve(&pool, m.viewer, THIRD).await?, None);
        assert_eq!(save().await, Err(Error::Invalid));
    }
    sqlx::query("UPDATE media_files SET available=true")
        .execute(&pool)
        .await?;
    assert_eq!(read().await?, Some(vec![part(SECOND), part(THIRD)]));
    for change in [
        "UPDATE edition_files SET retired=true WHERE file_id=$1",
        "DELETE FROM edition_files WHERE file_id=$1",
    ] {
        sqlx::query(change).bind(SECOND).execute(&pool).await?;
        assert_eq!(read().await?, Some(vec![]), "{change}");
        assert_eq!(resolve(&pool, m.viewer, THIRD).await?, None);
        assert_eq!(save().await, Err(Error::Invalid));
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn an_ambiguous_source_cannot_establish_a_movie_or_cut(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    let save = async || replace(&pool, m.admin, m.primary(), &[part(SECOND), part(THIRD)]).await;
    save().await?;
    let mut db = pool.acquire().await?;
    let other = catalog::create_item(&mut db, m.library, Item::Movie, "Other").await?;
    let other_cut = catalog::edition(&mut db, other, "Standard").await?;
    let alternate = catalog::edition(&mut db, m.item, "Theatrical").await?;
    for (file, edition) in [(SECOND, other_cut), (FIRST, alternate)] {
        catalog::link_file(&mut db, edition, file).await?;
        assert_eq!(save().await, Err(Error::Invalid));
        assert_eq!(list(&pool, m.viewer, m.item).await?, Some(vec![]));
        assert_eq!(resolve(&pool, m.viewer, SECOND).await?, None);
        sqlx::query("DELETE FROM edition_files WHERE edition_id=$1")
            .bind(edition)
            .execute(&mut *db)
            .await?;
        assert_eq!(resolve(&pool, m.viewer, SECOND).await?, Some(m.item));
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_the_default_cut_can_expose_its_continuations(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    let mut db = pool.acquire().await?;
    let alternate = catalog::edition(&mut db, m.item, "Alternate").await?;
    let original = sqlx::query_scalar(
        "INSERT INTO media_files(library_id,root_id,relative_path,fs_device,fs_inode,byte_length,modified_ns)
         SELECT library_id,root_id,'Alternate.mp4',1,4,50,1 FROM media_files WHERE id=$1 RETURNING id",
    )
    .bind(FIRST)
    .fetch_one(&mut *db)
    .await?;
    catalog::link_file(&mut db, alternate, original).await?;
    drop(db);
    assert_eq!(
        replace(&pool, m.admin, m.primary(), &[part(original)]).await,
        Err(Error::Invalid)
    );
    replace(&pool, m.admin, m.primary(), &[part(SECOND), part(THIRD)]).await?;
    let read = async || list(&pool, m.viewer, m.item).await;
    assert_eq!(read().await?, Some(vec![]));
    assert_eq!(resolve(&pool, m.viewer, SECOND).await?, None);
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(original)
        .execute(&pool)
        .await?;
    assert_eq!(read().await?, Some(vec![part(SECOND), part(THIRD)]));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_part_id_must_not_shadow_an_existing_catalog_item(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    let save = async || replace(&pool, m.admin, m.primary(), &[part(SECOND), part(THIRD)]).await;
    save().await?;
    sqlx::query("INSERT INTO items(id,library_id,kind,name) VALUES($1,$2,'movie','Collision')")
        .bind(SECOND)
        .bind(m.library)
        .execute(&pool)
        .await?;
    assert_eq!(resolve(&pool, m.viewer, SECOND).await?, None);
    assert_eq!(list(&pool, m.viewer, m.item).await?, Some(vec![]));
    assert_eq!(save().await, Err(Error::Invalid));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_missing_primary_cannot_promote_a_later_part(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    let save = async || replace(&pool, m.admin, m.primary(), &[part(SECOND), part(THIRD)]).await;
    save().await?;
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(FIRST)
        .execute(&pool)
        .await?;
    assert_eq!(save().await, Err(Error::Invalid));
    assert_eq!(resolve(&pool, m.viewer, SECOND).await?, None);
    assert_eq!(list(&pool, m.viewer, m.item).await?, None);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn shortening_or_clearing_does_not_promote_omitted_parts(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    let save = async |parts: &[Part]| replace(&pool, m.admin, m.primary(), parts).await;
    save(&[part(SECOND), part(THIRD)]).await?;
    m.assert_playback(
        &pool,
        &[FIRST],
        Some(vec![part(SECOND), part(THIRD)]),
        &[THIRD],
    )
    .await?;
    for _ in 0..2 {
        save(&[part(SECOND)]).await?;
        m.assert_playback(&pool, &[FIRST], Some(vec![part(SECOND)]), &[])
            .await?;
    }
    assert_eq!(
        save(&[part(SECOND), part(THIRD)]).await,
        Err(Error::Invalid)
    );
    save(&[]).await?;
    m.assert_playback(&pool, &[FIRST], Some(vec![]), &[])
        .await?;
    assert!(
        sources::available(&pool, m.viewer, m.item, Some(SECOND))
            .await?
            .is_empty()
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn removing_the_primary_link_withdraws_its_continuations(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    replace(&pool, m.admin, m.primary(), &[part(SECOND), part(THIRD)]).await?;
    m.assert_playback(
        &pool,
        &[FIRST],
        Some(vec![part(SECOND), part(THIRD)]),
        &[THIRD],
    )
    .await?;
    sqlx::query("DELETE FROM edition_files WHERE edition_id=$1 AND file_id=$2")
        .bind(m.edition)
        .bind(FIRST)
        .execute(&pool)
        .await?;
    m.assert_playback(&pool, &[], None, &[]).await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn removing_a_whole_edition_can_cascade_through_the_sequence(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    replace(&pool, m.admin, m.primary(), &[part(SECOND), part(THIRD)]).await?;
    sqlx::query("DELETE FROM editions WHERE id=$1")
        .bind(m.edition)
        .execute(&pool)
        .await?;
    m.assert_playback(&pool, &[], None, &[]).await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_conflicting_import_rolls_back_retirement_of_the_old_tail(pool: PgPool) -> TestResult {
    let other = Uuid::from_u128(40);
    let taken = Uuid::from_u128(50);
    let m =
        setup_with_extra_files(&pool, &[(other, "Other.mp4", 4), (taken, "End.mp4", 5)]).await?;
    let alternate = Primary {
        file: other,
        ..m.primary()
    };
    replace(&pool, m.admin, alternate, &[part(taken)]).await?;
    let save = async |parts: &[Part]| replace(&pool, m.admin, m.primary(), parts).await;
    save(&[part(SECOND), part(THIRD)]).await?;
    assert_eq!(
        save(&[part(SECOND), part(taken)]).await,
        Err(Error::Invalid)
    );
    m.assert_playback(
        &pool,
        &[FIRST, other],
        Some(vec![part(SECOND), part(THIRD)]),
        &[THIRD],
    )
    .await
}
