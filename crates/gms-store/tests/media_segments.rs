// SPDX-License-Identifier: AGPL-3.0-or-later

//! #92. Jellyfin 12.4.0 GET /MediaSegments/{itemId} returned an empty list
//! for a visible synthetic movie without markers. GMS scopes markers to a cut.

use gms_store::{
    accounts,
    catalog::{self, Item},
    media_segments::{Error, Kind::*, Segment, Source, list, replace},
};
use sqlx::PgPool;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Movie {
    admin: Uuid,
    viewer: Uuid,
    library: Uuid,
    item: Uuid,
    edition: Uuid,
    file: Uuid,
}

impl Movie {
    fn source(&self) -> Source {
        Source {
            item: self.item,
            edition: self.edition,
            file: self.file,
        }
    }
}

async fn setup(pool: &PgPool) -> TestResult<Movie> {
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
    let item = catalog::create_item(&mut db, library, Item::Movie, "Amber").await?;
    let edition = catalog::edition(&mut db, item, "Standard").await?;
    let root = catalog::register_root(&mut db, library, "/movies").await?;
    let file = sqlx::query_scalar(
        "INSERT INTO media_files(library_id,root_id,relative_path,fs_device,fs_inode,
                                 byte_length,modified_ns,duration_ns)
         VALUES($1,$2,'Amber.mp4',1,2,3,4,600000000000) RETURNING id",
    )
    .bind(library)
    .bind(root)
    .fetch_one(&mut *db)
    .await?;
    catalog::link_file(&mut db, edition, file).await?;
    Ok(Movie {
        admin,
        viewer,
        library,
        item,
        edition,
        file,
    })
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn visible_unmarked_movie_differs_from_unknown_or_denied(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    assert_eq!(list(&pool, m.viewer, m.item, &[]).await?, Some(vec![]));
    assert_eq!(list(&pool, m.viewer, Uuid::nil(), &[]).await?, None);
    accounts::set_grant(&pool, m.admin, m.viewer, m.library, false).await?;
    assert_eq!(list(&pool, m.viewer, m.item, &[]).await?, None);
    Ok(())
}

const INTRO: Segment = Segment {
    id: Uuid::from_u128(2),
    kind: Intro,
    start_ticks: 0,
    end_ticks: 12_345_678,
};
const OUTRO: Segment = Segment {
    id: Uuid::from_u128(1),
    kind: Outro,
    start_ticks: 5_000_000_001,
    end_ticks: 6_000_000_000,
};

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn stable_ids_and_100ns_ranges_survive_filtering_and_replacement(pool: PgPool) -> TestResult {
    let m = setup(&pool).await?;
    let save = async |rows: &[Segment]| replace(&pool, m.admin, m.source(), rows).await;
    let read = async |kinds: &[_]| list(&pool, m.viewer, m.item, kinds).await;
    let ad = Segment {
        id: Uuid::from_u128(3),
        kind: Commercial,
        start_ticks: 45_000_000,
        end_ticks: 90_000_000,
    };
    save(&[OUTRO, ad, INTRO]).await?;
    assert_eq!(read(&[]).await?, Some(vec![INTRO, ad, OUTRO]));
    assert_eq!(
        read(&[Outro, Intro, Intro]).await?,
        Some(vec![INTRO, OUTRO])
    );
    assert_eq!(read(&[Unknown, Preview, Recap]).await?, Some(vec![]));
    // A rescan can shorten the runtime after an import. Do not expose
    // out-of-bounds markers or discard those still within the new duration.
    sqlx::query("UPDATE media_files SET duration_ns=599999999999 WHERE id=$1")
        .bind(m.file)
        .execute(&pool)
        .await?;
    assert_eq!(read(&[]).await?, Some(vec![INTRO, ad]));
    save(&[INTRO]).await?;
    assert_eq!(read(&[]).await?, Some(vec![INTRO]));
    save(&[]).await?;
    assert_eq!(read(&[]).await?, Some(vec![]));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn unauthorized_or_invalid_replacement_preserves_every_original_marker(
    pool: PgPool,
) -> TestResult {
    let m = setup(&pool).await?;
    let save = async |actor, item, rows: &[Segment]| {
        replace(&pool, actor, Source { item, ..m.source() }, rows).await
    };
    save(m.admin, m.item, &[OUTRO]).await?;
    assert_eq!(save(m.viewer, m.item, &[]).await, Err(Error::Forbidden));
    assert_eq!(save(m.admin, Uuid::nil(), &[]).await, Err(Error::Invalid));
    for bad in [
        Segment {
            id: Uuid::nil(),
            ..OUTRO
        },
        Segment {
            start_ticks: -1,
            ..OUTRO
        },
        Segment {
            end_ticks: OUTRO.start_ticks,
            ..OUTRO
        },
        Segment {
            end_ticks: i64::MAX,
            ..OUTRO
        },
        Segment {
            id: INTRO.id,
            ..OUTRO
        },
        Segment {
            id: OUTRO.id,
            ..INTRO
        },
    ] {
        assert_eq!(
            save(m.admin, m.item, &[INTRO, bad]).await,
            Err(Error::Invalid),
            "{bad:?}"
        );
    }
    assert_eq!(list(&pool, m.viewer, m.item, &[]).await?, Some(vec![OUTRO]));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn choose_the_default_before_filtering_even_when_cuts_share_files(
    pool: PgPool,
) -> TestResult {
    let m = setup(&pool).await?;
    let mut db = pool.acquire().await?;
    let alternate = catalog::edition(&mut db, m.item, "Alternate").await?;
    catalog::link_file(&mut db, alternate, m.file).await?;
    drop(db);
    replace(&pool, m.admin, m.source(), &[OUTRO]).await?;
    let read = async |kinds: &[_]| list(&pool, m.viewer, m.item, kinds).await;
    assert_eq!(read(&[]).await?, Some(vec![]));
    replace(
        &pool,
        m.admin,
        Source {
            edition: alternate,
            ..m.source()
        },
        &[INTRO],
    )
    .await?;
    assert_eq!(read(&[]).await?, Some(vec![INTRO]));
    assert_eq!(read(&[Outro]).await?, Some(vec![]));
    sqlx::query("UPDATE edition_files SET retired=true WHERE edition_id=$1")
        .bind(alternate)
        .execute(&pool)
        .await?;
    assert_eq!(read(&[]).await?, Some(vec![OUTRO]));
    assert_eq!(
        replace(
            &pool,
            m.admin,
            Source {
                edition: alternate,
                ..m.source()
            },
            &[]
        )
        .await,
        Err(Error::Invalid)
    );
    accounts::set_grant(&pool, m.admin, m.viewer, m.library, false).await?;
    assert_eq!(read(&[]).await?, None);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn file_selection_skips_missing_unverified_unrecognized_or_unscanned_versions(
    pool: PgPool,
) -> TestResult {
    let m = setup(&pool).await?;
    let first = Uuid::from_u128(10);
    sqlx::query(
        "INSERT INTO media_files(id,library_id,root_id,relative_path,fs_device,fs_inode,byte_length,modified_ns)
         SELECT $1,library_id,root_id,'First.mkv',1,5,6,7 FROM media_files WHERE id=$2",
    )
    .bind(first)
    .bind(m.file)
    .execute(&pool)
    .await?;
    catalog::link_file(&mut *pool.acquire().await?, m.edition, first).await?;
    replace(&pool, m.admin, m.source(), &[OUTRO]).await?;
    replace(
        &pool,
        m.admin,
        Source {
            file: first,
            ..m.source()
        },
        &[INTRO],
    )
    .await?;
    let read = async || list(&pool, m.viewer, m.item, &[]).await;
    assert_eq!(read().await?, Some(vec![INTRO]));
    for update in [
        "UPDATE media_files SET available=false WHERE id=$1",
        "UPDATE media_files SET available=true,needs_review=true WHERE id=$1",
        "UPDATE media_files SET needs_review=false,relative_path='First.avi' WHERE id=$1",
        "UPDATE media_files SET relative_path='First.mkv',fs_device=NULL,fs_inode=NULL,
                                byte_length=NULL,modified_ns=NULL WHERE id=$1",
    ] {
        sqlx::query(update).bind(first).execute(&pool).await?;
        assert_eq!(read().await?, Some(vec![OUTRO]), "{update}");
        assert_eq!(
            replace(
                &pool,
                m.admin,
                Source {
                    file: first,
                    ..m.source()
                },
                &[]
            )
            .await,
            Err(Error::Invalid)
        );
    }
    sqlx::query("UPDATE media_files SET available=false")
        .execute(&pool)
        .await?;
    assert_eq!(read().await?, None);
    Ok(())
}
