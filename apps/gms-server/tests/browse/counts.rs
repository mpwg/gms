// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 GetItemCounts includes seasons and media folders in ItemCount.

use super::{Catalog, Item, PgPool, StatusCode, accounts, catalog, get, playable};
use gms_store::user_data::{self, Update};
use serde_json::json;

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn counts_separate_favorites_and_refresh_in_the_same_session(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let movies = c.library(&pool, "movies", "Films", true).await;
    let movie = playable(&pool, movies, Item::Movie, "Amber").await;
    let shows = c.library(&pool, "shows", "Television", true).await;
    let mut db = pool.acquire().await.unwrap();
    let series_id = catalog::create_item(&mut db, shows, Item::Series, "Blue")
        .await
        .unwrap();
    let season_id = catalog::create_item(
        &mut db,
        shows,
        Item::Season {
            series_id,
            number: 1,
        },
        "First",
    )
    .await
    .unwrap();
    drop(db);
    playable(
        &pool,
        shows,
        Item::Episode {
            season_id,
            number: 1,
        },
        "Interval",
    )
    .await;

    let expected = |movies, shows, total| {
        json!({
            "MovieCount":movies, "SeriesCount":shows, "EpisodeCount":shows, "ArtistCount":0,
            "ProgramCount":0, "TrailerCount":0, "SongCount":0, "AlbumCount":0, "MusicVideoCount":0,
            "BoxSetCount":0, "BookCount":0, "ItemCount":total
        })
    };
    let favorites = "/Items/Counts?isFavorite=true";
    assert_eq!(c.read("/Items/Counts").await, expected(1, 1, 6));
    assert_eq!(c.read(favorites).await, expected(0, 0, 0));
    user_data::update(
        &pool,
        c.reader,
        movie,
        Update {
            is_favorite: Some(true),
            ..Update::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(c.read(favorites).await, expected(1, 0, 1));
    assert_eq!(
        c.read("/Items/Counts?IsFavorite=false").await,
        expected(0, 1, 5)
    );
    accounts::set_grant(&pool, c.admin, c.reader, movies, false)
        .await
        .unwrap();
    assert_eq!(c.read("/Items/Counts").await, expected(0, 1, 4));
    assert_eq!(c.read(favorites).await, expected(0, 0, 0));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn counts_validates_the_favorite_flag_after_login(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    get(&c.app, "/Items/Counts", None, StatusCode::UNAUTHORIZED).await;
    c.validation_error(
        "/Items/Counts?isFavorite=invalid",
        "isFavorite",
        "The value 'invalid' is not valid.",
    )
    .await;
}
