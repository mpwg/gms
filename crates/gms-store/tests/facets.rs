// SPDX-License-Identifier: AGPL-3.0-or-later

//! #88. Jellyfin 12.4.0 exposed two years for three synthetic films in
//! /Items/Filters, a TotalRecordCount of three in /Years?includeItemTypes=Movie,
//! and per-type counts for each genre in /Genres. /Years/2025 counted two
//! films and one series, with zero episodes from that year.

use gms_store::{
    browse::{
        Filter,
        facets::{Genre, Year, load},
    },
    catalog::{self, Item},
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

fn genre(name: &str, movies: i64, series: i64) -> Genre {
    Genre {
        name: name.into(),
        key: name.to_ascii_lowercase(),
        movies,
        series,
    }
}

fn year(year: i32, movies: i64, series: i64, episodes: i64) -> Year {
    Year {
        year,
        movies,
        series,
        episodes,
    }
}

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

async fn attach(db: &mut PgConnection, library: Uuid, item: Uuid) -> sqlx::Result<Uuid> {
    let root = catalog::register_root(db, library, &format!("/library/{library}")).await?;
    let file = Uuid::new_v4();
    catalog::save_file(db, library, root, file, &format!("{file}.mkv")).await?;
    let edition = catalog::edition(db, item, "Standard").await?;
    catalog::link_file(db, edition, file).await?;
    Ok(file)
}

async fn categories(
    db: &mut PgConnection,
    item: Uuid,
    year: i32,
    genres: &[&str],
) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "WITH manager AS (
             INSERT INTO managed_instances(library_id,service)
             SELECT library_id,CASE kind WHEN 'movie' THEN 'radarr' ELSE 'sonarr' END
             FROM items WHERE id=$1 RETURNING id
         )
         INSERT INTO managed_titles(library_id,instance_id,item_id,kind,path,year,genres)
         SELECT i.library_id,m.id,i.id,i.kind,'/media/Title',$2,$3
         FROM items i CROSS JOIN manager m WHERE i.id=$1 RETURNING instance_id",
    )
    .bind(item)
    .bind(year)
    .bind(genres)
    .fetch_one(db)
    .await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn choices_only_include_distinct_available_values_with_current_access(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let (actor, movies) = setup(&mut db, "movies").await?;
    let hidden = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES('Private','movies') RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    for (library, name, year, genres) in [
        (movies, "River", 2017, ["Drama", "Adventure", "drama"]),
        (movies, "Echo", 2024, ["drama", "Comedy", "Comedy"]),
        (movies, "Lake", 2017, ["Comedy", "Drama", "Drama"]),
        (hidden, "Unknown", 1900, ["Hidden", "Adventure", "Drama"]),
    ] {
        let item = catalog::create_item(&mut db, library, Item::Movie, name).await?;
        attach(&mut db, library, item).await?;
        categories(&mut db, item, year, &genres).await?;
    }
    let gone = catalog::create_item(&mut db, movies, Item::Movie, "Lost").await?;
    categories(&mut db, gone, 2001, &["Missing"]).await?;
    let file = attach(&mut db, movies, gone).await?;
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(file)
        .execute(&mut *db)
        .await?;
    drop(db);

    let filter = Filter {
        kinds: &["movie"],
        ..Default::default()
    };
    let choices = load(&pool, actor, &filter).await?;
    assert_eq!(choices.total, 3);
    assert_eq!(
        choices.genres,
        [
            genre("Adventure", 1, 0),
            genre("Comedy", 2, 0),
            genre("Drama", 3, 0)
        ]
    );
    let expected = [year(2017, 2, 0, 0), year(2024, 1, 0, 0)];
    assert_eq!(choices.years, expected);
    let scoped = Filter {
        parent_id: Some(movies),
        ..Default::default()
    };
    assert_eq!(load(&pool, actor, &scoped).await?.years, expected);
    sqlx::query("DELETE FROM library_grants WHERE user_id=$1")
        .bind(actor)
        .execute(&pool)
        .await?;
    for denied in [actor, Uuid::nil()] {
        let empty = load(&pool, denied, &filter).await?;
        assert!(empty.genres.is_empty() && empty.years.is_empty());
        assert_eq!(empty.total, 0);
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn parents_recursion_and_kinds_scope_series_and_utc_premiere_years(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let (actor, shows) = setup(&mut db, "shows").await?;
    let series_id = catalog::create_item(&mut db, shows, Item::Series, "Wave").await?;
    let season_id = catalog::create_item(
        &mut db,
        shows,
        Item::Season {
            series_id,
            number: 1,
        },
        "First",
    )
    .await?;
    let ep = catalog::create_item(
        &mut db,
        shows,
        Item::Episode {
            season_id,
            number: 1,
        },
        "Pilot",
    )
    .await?;
    let episode_file = attach(&mut db, shows, ep).await?;
    sqlx::query("INSERT INTO tracks(file_id,number,kind,language) VALUES($1,1,'audio','DEU')")
        .bind(episode_file)
        .execute(&mut *db)
        .await?;
    categories(&mut db, series_id, 2025, &["Comedy", "comedy"]).await?;
    sqlx::query(
        "INSERT INTO premieres(item_id,premiere_at) VALUES
         ($1,'1900-06-01 10:00+00'),($2,'2021-01-01 01:00+02'),($3,'2022-05-01 08:00+00')",
    )
    .bind(series_id)
    .bind(season_id)
    .bind(ep)
    .execute(&mut *db)
    .await?;
    let movies = sqlx::query_scalar(
        "WITH folder AS (INSERT INTO libraries(name,kind) VALUES('Films','movies') RETURNING id)
         INSERT INTO library_grants(user_id,library_id) SELECT $1,id FROM folder RETURNING library_id")
        .bind(actor).fetch_one(&mut *db).await?;
    let movie = catalog::create_item(&mut db, movies, Item::Movie, "Sketch").await?;
    attach(&mut db, movies, movie).await?;
    attach(&mut db, movies, movie).await?;
    categories(&mut db, movie, 2025, &["Comedy", "comedy"]).await?;
    let other = catalog::create_item(&mut db, movies, Item::Movie, "First Light").await?;
    attach(&mut db, movies, other).await?;
    categories(&mut db, other, 2025, &[]).await?;
    drop(db);
    let mixed = load(
        &pool,
        actor,
        &Filter {
            kinds: &["series", "movie"],
            ..Default::default()
        },
    )
    .await?;
    assert_eq!(mixed.total, 3);
    assert_eq!(mixed.years, [year(2025, 2, 1, 0)]);
    assert_eq!(mixed.genres, [genre("Comedy", 1, 1)]);
    let series_genres = [genre("Comedy", 0, 1)];
    let episode_year = year(2022, 0, 0, 1);
    let season_year = year(2020, 0, 0, 0);
    let series_year = year(2025, 0, 1, 0);
    for (parent, recursive, kinds, years, genres) in [
        (
            shows,
            false,
            &[][..],
            &[series_year][..],
            &series_genres[..],
        ),
        (
            shows,
            true,
            &[],
            &[season_year, episode_year, series_year],
            &series_genres,
        ),
        (series_id, false, &[], &[season_year], &[]),
        (series_id, true, &[], &[season_year, episode_year], &[]),
        (season_id, false, &[], &[episode_year], &[]),
        (shows, true, &["episode"], &[episode_year], &[]),
        (shows, true, &["movie"], &[], &[]),
    ] {
        let filter = Filter {
            parent_id: Some(parent),
            recursive,
            kinds,
            limit: Some(0),
            years: &[1900],
            genres: &["Other".into()],
            ..Default::default()
        };
        let choices = load(&pool, actor, &filter).await?;
        assert_eq!(choices.years, years, "{filter:?}");
        assert_eq!(choices.genres, genres, "{filter:?}");
        if recursive && years.contains(&episode_year) {
            assert_eq!(choices.audio, ["deu"]);
        } else {
            assert!(choices.audio.is_empty());
        }
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn conflicting_manager_metadata_needs_a_matching_instance(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let (actor, movies) = setup(&mut db, "movies").await?;
    let item = catalog::create_item(&mut db, movies, Item::Movie, "Movie").await?;
    attach(&mut db, movies, item).await?;
    let right = categories(&mut db, item, 2018, &["Drama"]).await?;
    categories(&mut db, item, 2023, &["Comedy"]).await?;
    drop(db);
    let filter = Filter::default();
    let ambiguous = load(&pool, actor, &filter).await?;
    assert!(ambiguous.genres.is_empty() && ambiguous.years.is_empty());
    assert_eq!(ambiguous.total, 1);
    sqlx::query(
        "INSERT INTO external_ids(library_id,item_id,kind,instance,source,external_id)
        VALUES($1,$2,'movie',$3,'radarr','123')",
    )
    .bind(movies)
    .bind(item)
    .bind(right.simple().to_string())
    .execute(&pool)
    .await?;
    let choices = load(&pool, actor, &filter).await?;
    assert_eq!(choices.genres, [genre("Drama", 1, 0)]);
    assert_eq!(choices.years, [year(2018, 1, 0, 0)]);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn recursive_language_filters_only_use_active_tracks_on_current_visible_files(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let (actor, movies) = setup(&mut db, "movies").await?;
    let item = catalog::create_item(&mut db, movies, Item::Movie, "River").await?;
    let first = attach(&mut db, movies, item).await?;
    let second = attach(&mut db, movies, item).await?;
    sqlx::query(
        "INSERT INTO tracks(file_id,number,kind,language,enabled) VALUES
          ($1,1,'audio',' ENG ',true),($1,2,'audio',NULL,NULL),
          ($1,3,'subtitle','PT-BR',true),($1,4,'subtitle','  ',true),
          ($1,5,'video','ita',true),($1,6,'audio','nld',false),
          ($2,1,'audio','eng',true),($2,2,'audio','FRA',true),
          ($2,3,'subtitle','pt-br',NULL),($2,4,'subtitle','JPN',true)",
    )
    .bind(first)
    .bind(second)
    .execute(&mut *db)
    .await?;
    let hidden = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES('Private','movies') RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    let private = catalog::create_item(&mut db, hidden, Item::Movie, "Private").await?;
    let hidden_file = attach(&mut db, hidden, private).await?;
    let retired = attach(&mut db, movies, item).await?;
    let missing = attach(&mut db, movies, item).await?;
    let review = attach(&mut db, movies, item).await?;
    sqlx::query("UPDATE edition_files SET retired=true WHERE file_id=$1")
        .bind(retired)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(missing)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE media_files SET needs_review=true WHERE id=$1")
        .bind(review)
        .execute(&mut *db)
        .await?;
    for file in [hidden_file, retired, missing, review] {
        sqlx::query(
            "INSERT INTO tracks(file_id,number,kind,language) VALUES
                        ($1,1,'audio','rus'),($1,2,'subtitle','spa')",
        )
        .bind(file)
        .execute(&mut *db)
        .await?;
    }
    drop(db);
    let flat = load(&pool, actor, &Filter::default()).await?;
    assert!(flat.audio.is_empty() && flat.subtitles.is_empty());
    let recursive = Filter {
        recursive: true,
        ..Default::default()
    };
    let result = load(&pool, actor, &recursive).await?;
    assert_eq!(result.total, 1);
    assert_eq!(result.audio, ["eng", "fra", "und"]);
    assert_eq!(result.subtitles, ["jpn", "pt-br", "und"]);
    sqlx::query("DELETE FROM library_grants WHERE user_id=$1")
        .bind(actor)
        .execute(&pool)
        .await?;
    let denied = load(&pool, actor, &recursive).await?;
    assert!(denied.audio.is_empty() && denied.subtitles.is_empty());
    Ok(())
}
