// SPDX-License-Identifier: AGPL-3.0-or-later

//! #88. Jellyfin 12.4.0 GET /Items/Latest grouped the two synthetic Harbor
//! episodes after limiting. GMS uses each active file's first import time.

use gms_store::{
    browse::{
        Filter,
        latest::{Recent, load},
    },
    catalog::{self, Item},
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

async fn setup(db: &mut PgConnection, kind: &str) -> sqlx::Result<(Uuid, Uuid)> {
    sqlx::query_as(
        "WITH viewer AS (
             INSERT INTO users(username,enabled) VALUES('Robin',true) RETURNING id
         ), folder AS (
             INSERT INTO libraries(name,kind) VALUES('Visible',$1) RETURNING id
         ) INSERT INTO library_grants(user_id,library_id)
           SELECT viewer.id,folder.id FROM viewer,folder RETURNING user_id,library_id",
    )
    .bind(kind)
    .fetch_one(db)
    .await
}

async fn attach(db: &mut PgConnection, library: Uuid, item: Uuid, day: i32) -> sqlx::Result<Uuid> {
    let root = catalog::register_root(db, library, &format!("/library/{library}")).await?;
    let file = Uuid::new_v4();
    catalog::save_file(db, library, root, file, &format!("{file}.mkv")).await?;
    let edition = catalog::edition(db, item, "Standard").await?;
    catalog::link_file(db, edition, file).await?;
    sqlx::query("UPDATE media_files SET imported_at=TIMESTAMPTZ '2025-01-01 UTC' + $2 * INTERVAL '1 day' WHERE id=$1")
        .bind(file)
        .bind(day)
        .execute(db)
        .await?;
    Ok(file)
}

fn selection(rows: Vec<Recent>) -> Vec<(Uuid, Option<i64>)> {
    rows.into_iter()
        .map(|r| (r.entry.id, r.child_count))
        .collect()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn global_and_scoped_feeds_group_distinct_episodes_after_limiting(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let (actor, shows) = setup(&mut db, "shows").await?;
    let series_id = catalog::create_item(&mut db, shows, Item::Series, "Harbor").await?;
    let season_id = catalog::create_item(
        &mut db,
        shows,
        Item::Season {
            series_id,
            number: 1,
        },
        "Winter",
    )
    .await?;
    let sunset = catalog::create_item(
        &mut db,
        shows,
        Item::Episode {
            season_id,
            number: 1,
        },
        "Sunset",
    )
    .await?;
    attach(&mut db, shows, sunset, 1).await?;
    attach(&mut db, shows, sunset, 2).await?;
    let query = async |parent_id, kinds: &[&str], limit, group| {
        let filter = Filter {
            parent_id,
            kinds,
            limit,
            ..Default::default()
        };
        load(&pool, actor, &filter, None, group)
            .await
            .map(selection)
    };
    assert_eq!(query(None, &[], None, true).await?, [(sunset, None)]);
    let noon = catalog::create_item(
        &mut db,
        shows,
        Item::Episode {
            season_id,
            number: 2,
        },
        "Noon",
    )
    .await?;
    attach(&mut db, shows, noon, 4).await?;
    drop(db);
    // Jellyfin 12.4.0 reports ChildCount only on the global feed. Inside
    // a parent it always returns the series, including at a limit of one.
    for kinds in [&[][..], &["episode"][..]] {
        assert_eq!(
            query(None, kinds, None, true).await?,
            [(series_id, Some(2))]
        );
        assert_eq!(query(None, kinds, Some(1), true).await?, [(noon, None)]);
        for parent in [shows, series_id, season_id] {
            for limit in [None, Some(1)] {
                assert_eq!(
                    query(Some(parent), kinds, limit, true).await?,
                    [(series_id, None)]
                );
            }
        }
    }
    for parent in [None, Some(shows), Some(series_id), Some(season_id)] {
        assert_eq!(
            query(parent, &[], None, false).await?,
            [(noon, None), (sunset, None)]
        );
    }
    assert_eq!(
        query(None, &["series"], None, true).await?,
        [(series_id, None)]
    );
    assert_eq!(
        query(Some(series_id), &["season"], None, true).await?,
        [(season_id, None)]
    );
    assert!(
        query(Some(season_id), &["series"], None, false)
            .await?
            .is_empty()
    );
    assert!(query(Some(Uuid::nil()), &[], None, true).await?.is_empty());

    // The movie falls between the two episodes. Grouping cannot refill a
    // limited list, and a grouped series keeps its newest episode's position.
    let movies = sqlx::query_scalar(
        "WITH folder AS (
             INSERT INTO libraries(name,kind) VALUES('Films','movies') RETURNING id
         ) INSERT INTO library_grants(user_id,library_id) SELECT $1,id FROM folder RETURNING library_id"
    ).bind(actor).fetch_one(&pool).await?;
    let mut db = pool.acquire().await?;
    let film = catalog::create_item(&mut db, movies, Item::Movie, "Amber").await?;
    attach(&mut db, movies, film, 3).await?;
    drop(db);
    assert_eq!(
        query(None, &[], Some(2), true).await?,
        [(noon, None), (film, None)]
    );
    assert_eq!(
        query(None, &[], None, true).await?,
        [(series_id, Some(2)), (film, None)]
    );
    assert_eq!(
        query(None, &["series", "movie"], None, true).await?,
        [(series_id, None), (film, None)]
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn visibility_played_and_file_state_are_checked_before_limiting(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let (actor, movies) = setup(&mut db, "movies").await?;
    let hidden = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES('Hidden','movies') RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    let old = catalog::create_item(&mut db, movies, Item::Movie, "Amber").await?;
    let new = catalog::create_item(&mut db, movies, Item::Movie, "Zinc").await?;
    let private = catalog::create_item(&mut db, hidden, Item::Movie, "Hidden").await?;
    attach(&mut db, movies, old, 1).await?;
    attach(&mut db, movies, new, 2).await?;
    let gone = attach(&mut db, movies, old, 3).await?;
    let review = attach(&mut db, movies, old, 4).await?;
    let retired = attach(&mut db, movies, old, 5).await?;
    attach(&mut db, hidden, private, 6).await?;
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(gone)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE media_files SET needs_review=true WHERE id=$1")
        .bind(review)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE edition_files SET retired=true WHERE file_id=$1")
        .bind(retired)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "INSERT INTO user_item_data(user_id,item_id,played,play_count) VALUES($1,$2,true,1)",
    )
    .bind(actor)
    .bind(new)
    .execute(&mut *db)
    .await?;
    drop(db);
    let filter = Filter {
        limit: Some(1),
        ..Default::default()
    };
    let read = async |played| {
        load(&pool, actor, &filter, played, true)
            .await
            .map(selection)
    };
    // With no configuration row the account inherits HidePlayedInLatest=true.
    assert_eq!(read(None).await?, [(old, None)]);
    assert_eq!(read(Some(true)).await?, [(new, None)]);
    assert_eq!(read(Some(false)).await?, [(old, None)]);
    sqlx::query(
        r#"INSERT INTO user_configuration(user_id,settings) VALUES($1,'{"HidePlayedInLatest":false}')"#,
    )
    .bind(actor)
    .execute(&pool)
    .await?;
    assert_eq!(read(None).await?, [(new, None)]);
    assert_eq!(read(Some(true)).await?, [(new, None)]);
    assert_eq!(read(Some(false)).await?, [(old, None)]);
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await?;
    assert!(read(None).await?.is_empty());
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn equal_import_dates_use_stable_ids_and_default_to_twenty(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let (actor, library) = setup(&mut db, "movies").await?;
    let mut expected = Vec::new();
    for n in 0..21 {
        let item =
            catalog::create_item(&mut db, library, Item::Movie, &format!("Film {n}")).await?;
        attach(&mut db, library, item, 1).await?;
        expected.push((item, None));
    }
    drop(db);
    expected.sort();
    let mut filter = Filter::default();
    assert_eq!(
        selection(load(&pool, actor, &filter, None, true).await?),
        expected[..20]
    );
    filter.limit = Some(0);
    assert!(load(&pool, actor, &filter, None, true).await?.is_empty());
    Ok(())
}
