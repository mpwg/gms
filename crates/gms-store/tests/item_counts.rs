// SPDX-License-Identifier: AGPL-3.0-or-later

//! #88. Jellyfin 12.4.0 GET /Items/Counts with synthetic movies and shows.

use gms_store::{
    accounts,
    browse::counts,
    catalog::{self, Item},
    user_data::{self, Update},
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

async fn counts(pool: &PgPool, actor: Uuid, favorite: Option<bool>) -> sqlx::Result<[i64; 4]> {
    let c = counts::load(pool, actor, favorite).await?;
    Ok([c.movies, c.series, c.episodes, c.total])
}

async fn attach(db: &mut PgConnection, library: Uuid, item: Uuid, path: &str) -> sqlx::Result<()> {
    let root = catalog::register_root(db, library, &format!("/library/{library}")).await?;
    let file = Uuid::new_v4();
    catalog::save_file(db, library, root, file, path).await?;
    let edition = catalog::edition(db, item, "Standard").await?;
    catalog::link_file(db, edition, file).await
}

struct Fixture {
    admin: Uuid,
    viewer: Uuid,
    movies: Uuid,
    shows: Uuid,
    movie: Uuid,
    season: Uuid,
    episode: Uuid,
}

async fn fixture(pool: &PgPool) -> sqlx::Result<Fixture> {
    let (admin,viewer,movies,shows,private) = sqlx::query_as(
        "WITH users AS (
            INSERT INTO users(username,role,enabled) VALUES('Admin','admin',true),('Viewer','user',true)
            RETURNING id,role
         ), folders AS (
            INSERT INTO libraries(name,kind) VALUES('Films','movies'),('TV','shows'),('Private','movies')
            RETURNING id,name
         )
         SELECT (SELECT id FROM users WHERE role='admin'),(SELECT id FROM users WHERE role='user'),
                (SELECT id FROM folders WHERE name='Films'),(SELECT id FROM folders WHERE name='TV'),
                (SELECT id FROM folders WHERE name='Private')",
    ).fetch_one(pool).await?;
    let mut db = pool.acquire().await?;
    sqlx::query("INSERT INTO library_grants VALUES ($1,$2),($1,$3)")
        .bind(viewer)
        .bind(movies)
        .bind(shows)
        .execute(&mut *db)
        .await?;
    let movie = catalog::create_item(&mut db, movies, Item::Movie, "River").await?;
    attach(&mut db, movies, movie, "River.mkv").await?;
    attach(&mut db, movies, movie, "River 4K.mkv").await?;
    let hidden = catalog::create_item(&mut db, private, Item::Movie, "Sun").await?;
    attach(&mut db, private, hidden, "Sun.mkv").await?;
    let series_id = catalog::create_item(&mut db, shows, Item::Series, "Wave").await?;
    let season = catalog::create_item(
        &mut db,
        shows,
        Item::Season {
            series_id,
            number: 1,
        },
        "Season 1",
    )
    .await?;
    let episode = catalog::create_item(
        &mut db,
        shows,
        Item::Episode {
            season_id: season,
            number: 1,
        },
        "Pilot",
    )
    .await?;
    attach(&mut db, shows, episode, "Pilot.mkv").await?;
    Ok(Fixture {
        admin,
        viewer,
        movies,
        shows,
        movie,
        season,
        episode,
    })
}

async fn favorite(pool: &PgPool, actor: Uuid, item: Uuid) -> sqlx::Result<()> {
    let patch = Update {
        is_favorite: Some(true),
        ..Update::default()
    };
    assert!(
        user_data::update(pool, actor, item, patch)
            .await?
            .unwrap()
            .is_favorite
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reference_total_includes_season_and_two_folders_but_no_hidden_or_duplicate_items(
    pool: PgPool,
) -> sqlx::Result<()> {
    let f = fixture(&pool).await?;
    assert_eq!(counts(&pool, f.viewer, None).await?, [1, 1, 1, 6]);
    assert_eq!(counts(&pool, f.viewer, Some(true)).await?, [0, 0, 0, 0]);
    assert_eq!(counts(&pool, f.viewer, Some(false)).await?, [1, 1, 1, 6]);
    assert_eq!(counts(&pool, f.admin, None).await?, [2, 1, 1, 8]);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn favorites_are_personal_and_do_not_implicitly_include_parent_folders(
    pool: PgPool,
) -> sqlx::Result<()> {
    let f = fixture(&pool).await?;
    favorite(&pool, f.admin, f.movie).await?;
    favorite(&pool, f.viewer, f.season).await?;
    favorite(&pool, f.viewer, f.episode).await?;
    assert_eq!(counts(&pool, f.viewer, Some(true)).await?, [0, 0, 1, 2]);
    assert_eq!(counts(&pool, f.viewer, Some(false)).await?, [1, 1, 0, 4]);
    assert_eq!(counts(&pool, f.admin, Some(true)).await?, [1, 0, 0, 1]);
    assert_eq!(counts(&pool, f.viewer, None).await?, [1, 1, 1, 6]);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn losing_the_last_episode_keeps_the_readable_library_folder(
    pool: PgPool,
) -> sqlx::Result<()> {
    let f = fixture(&pool).await?;
    favorite(&pool, f.viewer, f.episode).await?;
    sqlx::query("UPDATE media_files SET available=false WHERE library_id=$1")
        .bind(f.shows)
        .execute(&pool)
        .await?;
    assert_eq!(counts(&pool, f.viewer, None).await?, [1, 0, 0, 3]);
    assert_eq!(counts(&pool, f.viewer, Some(true)).await?, [0, 0, 0, 0]);
    sqlx::query("UPDATE media_files SET needs_review=true WHERE library_id=$1")
        .bind(f.movies)
        .execute(&pool)
        .await?;
    assert_eq!(counts(&pool, f.viewer, Some(false)).await?, [0, 0, 0, 2]);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn revocation_and_disabling_apply_even_to_saved_favorites(pool: PgPool) -> sqlx::Result<()> {
    let f = fixture(&pool).await?;
    favorite(&pool, f.viewer, f.movie).await?;
    favorite(&pool, f.admin, f.episode).await?;
    accounts::set_grant(&pool, f.admin, f.viewer, f.movies, false)
        .await
        .unwrap();
    assert_eq!(counts(&pool, f.viewer, None).await?, [0, 1, 1, 4]);
    assert_eq!(counts(&pool, f.viewer, Some(true)).await?, [0, 0, 0, 0]);
    accounts::set_grant(&pool, f.admin, f.viewer, f.shows, false)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(f.admin)
        .execute(&pool)
        .await?;
    for denied in [f.viewer, f.admin, Uuid::nil()] {
        for filter in [None, Some(false), Some(true)] {
            assert_eq!(counts(&pool, denied, filter).await?, [0, 0, 0, 0]);
        }
    }
    Ok(())
}
