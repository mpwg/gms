// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 GetAncestors returns a bare list, nearest folder first.
//! The synthetic hierarchy below exercises GMS with the reference ordering.

use super::{Catalog, Item, PgPool, StatusCode, Uuid, accounts, catalog, get, playable};

fn path(id: Uuid) -> String {
    format!("/Items/{}/Ancestors", id.simple())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ancestors_follow_each_visible_parent_up_to_the_same_user_root(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let shows = c.library(&pool, "shows", "Television", true).await;
    let films = c.library(&pool, "movies", "Cinema", true).await;
    let movie = playable(&pool, films, Item::Movie, "Valley").await;
    let mut db = pool.acquire().await.unwrap();
    let series_id = catalog::create_item(&mut db, shows, Item::Series, "Harbor")
        .await
        .unwrap();
    let season_id = catalog::create_item(
        &mut db,
        shows,
        Item::Season {
            series_id,
            number: 2,
        },
        "Winter",
    )
    .await
    .unwrap();
    drop(db);
    let episode = playable(
        &pool,
        shows,
        Item::Episode {
            season_id,
            number: 3,
        },
        "Crossing",
    )
    .await;
    let root = c.read("/Items/Root").await;
    let root = Uuid::parse_str(root["Id"].as_str().unwrap()).unwrap();

    let television = [
        (season_id, "Season", "Winter"),
        (series_id, "Series", "Harbor"),
        (shows, "CollectionFolder", "Television"),
        (root, "UserRootFolder", "Root"),
    ];
    let cinema = [
        (films, "CollectionFolder", "Cinema"),
        (root, "UserRootFolder", "Root"),
    ];
    for (id, expected) in [
        (episode, &television[..]),
        (season_id, &television[1..]),
        (series_id, &television[2..]),
        (shows, &television[3..]),
        (movie, &cinema[..]),
        (root, &[]),
    ] {
        let response = c.read(&path(id)).await;
        let folders = response.as_array().unwrap();
        assert_eq!(folders.len(), expected.len(), "{id}");
        for (folder, &(parent, kind, name)) in folders.iter().zip(expected) {
            assert_eq!(folder["Id"], parent.simple().to_string());
            assert_eq!(folder["Type"], kind);
            assert_eq!(folder["Name"], name);
            assert_eq!(folder["IsFolder"], true);
            assert_eq!(folder["MediaType"], "Unknown");
        }
        for pair in folders.windows(2) {
            assert_eq!(pair[0]["ParentId"], pair[1]["Id"]);
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ancestors_authenticate_before_validation_and_hide_revoked_items_and_libraries(
    pool: PgPool,
) {
    let c = Catalog::new(&pool).await;
    let malformed = "/Items/wrong/Ancestors";
    get(&c.app, malformed, None, StatusCode::UNAUTHORIZED).await;
    c.validation_error(malformed, "itemId", "The value 'wrong' is not valid.")
        .await;
    let library = c.library(&pool, "movies", "Cinema", true).await;
    let movie = playable(&pool, library, Item::Movie, "Valley").await;
    assert_eq!(c.read(&path(movie)).await[0]["Name"], "Cinema");
    accounts::set_grant(&pool, c.admin, c.reader, library, false)
        .await
        .unwrap();

    let missing = get(
        &c.app,
        &path(Uuid::nil()),
        Some(&c.token),
        StatusCode::NOT_FOUND,
    )
    .await;
    for id in [movie, library] {
        let denied = get(&c.app, &path(id), Some(&c.token), StatusCode::NOT_FOUND).await;
        assert_eq!(denied, missing);
    }
    let spoof = format!("{}?userId={}", path(movie), c.admin);
    get(&c.app, &spoof, Some(&c.token), StatusCode::FORBIDDEN).await;
}
