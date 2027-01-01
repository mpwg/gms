// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local #88 checks against the Jellyfin 12.4.0 GetSuggestions contract
//! and observed paging behaviour of the unmodified reference server.

use super::{Catalog, Item, PgPool, StatusCode, Uuid, accounts, catalog, get, playable};
use gms_store::user_data::{self, Update};
use serde_json::json;

async fn start_show(pool: &PgPool, actor: Uuid, library: Uuid, name: &str) -> (Uuid, Uuid) {
    let mut db = pool.acquire().await.unwrap();
    let series_id = catalog::create_item(&mut db, library, Item::Series, name)
        .await
        .unwrap();
    let season_id = catalog::create_item(
        &mut db,
        library,
        Item::Season {
            series_id,
            number: 1,
        },
        "First",
    )
    .await
    .unwrap();
    drop(db);
    let episode = |number| Item::Episode { season_id, number };
    let first = playable(pool, library, episode(1), "Opening").await;
    let next = playable(pool, library, episode(2), "Crossing").await;
    user_data::update(
        pool,
        actor,
        first,
        Update {
            played: Some(true),
            ..Update::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    (series_id, next)
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn suggestions_and_next_up_recheck_grants_for_the_same_session(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let first = c.library(&pool, "shows", "Coast", true).await;
    let second = c.library(&pool, "shows", "Inland", true).await;
    let (series, next) = start_show(&pool, c.reader, first, "Harbor").await;
    // Both series have activity, so neither query can rely on history for access.
    start_show(&pool, c.reader, second, "Forest").await;
    accounts::set_grant(&pool, c.admin, c.reader, second, false)
        .await
        .unwrap();

    let shows = "/Items/Suggestions?type=Series&enableTotalRecordCount=true";
    for (path, expected) in [("/Shows/NextUp", next), (shows, series)] {
        let page = c.read(path).await;
        assert_eq!(page["TotalRecordCount"], 1, "{path}");
        assert_eq!(page["Items"].as_array().unwrap().len(), 1, "{path}");
        assert_eq!(
            page["Items"][0]["Id"],
            expected.simple().to_string(),
            "{path}"
        );
    }

    accounts::set_grant(&pool, c.admin, c.reader, first, false)
        .await
        .unwrap();
    for path in ["/Shows/NextUp", shows, "/Items/Suggestions"] {
        assert_eq!(
            c.read(path).await,
            json!({"Items": [], "TotalRecordCount": 0, "StartIndex": 0}),
            "{path}"
        );
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn suggestions_intersect_item_and_media_types_before_paging(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let films = c.library(&pool, "movies", "Cinema", true).await;
    let shows = c.library(&pool, "shows", "Television", true).await;
    playable(&pool, films, Item::Movie, "Valley").await;
    start_show(&pool, c.reader, shows, "Harbor").await;
    for (query, expected) in [
        ("type=Movie", vec!["Movie"]),
        ("type=Series,Movie", vec!["Movie", "Series"]),
        ("Type=Series&type=Movie&type=Movie", vec!["Movie", "Series"]),
        ("type=Season", vec!["Season"]),
        ("mediaType=Video", vec!["Episode", "Episode", "Movie"]),
        (
            "mediaType=Audio,Video&type=episode",
            vec!["Episode", "Episode"],
        ),
        (
            "mediaType=Audio&mediaType=Video&type=Movie,Series",
            vec!["Movie"],
        ),
        ("mediaType=Video&type=Series", vec![]),
        ("type=Audio", vec![]),
        ("mediaType=Audio", vec![]),
        (
            "type=Invalid",
            vec!["Episode", "Episode", "Movie", "Season", "Series"],
        ),
    ] {
        let page = c.read(&format!("/Items/Suggestions?{query}")).await;
        let mut kinds: Vec<_> = page["Items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["Type"].as_str().unwrap())
            .collect();
        kinds.sort_unstable();
        assert_eq!(kinds, expected, "{query}");
        assert_eq!(page["TotalRecordCount"], expected.len(), "{query}");
    }

    for (query, start, size, total) in [
        ("limit=1", 0, 1, 1),
        ("limit=1&enableTotalRecordCount=false", 0, 1, 1),
        ("limit=1&startIndex=1&enableTotalRecordCount=true", 1, 1, 2),
        ("limit=0", 0, 0, 0),
        ("startIndex=9", 9, 0, 0),
        ("startIndex=9&EnableTotalRecordCount=true", 9, 0, 2),
    ] {
        let page = c
            .read(&format!("/Items/Suggestions?type=Episode&{query}"))
            .await;
        assert_eq!(page["StartIndex"], start, "{query}");
        assert_eq!(page["Items"].as_array().unwrap().len(), size, "{query}");
        assert_eq!(page["TotalRecordCount"], total, "{query}");
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn suggestions_require_the_current_account_before_validating_paging(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    for field in ["startIndex", "enableTotalRecordCount"] {
        let malformed = format!("/Items/Suggestions?{field}=bogus");
        get(&c.app, &malformed, None, StatusCode::UNAUTHORIZED).await;
        c.validation_error(&malformed, field, "The value 'bogus' is not valid.")
            .await;
    }
    get(
        &c.app,
        &format!("/Items/Suggestions?userId={}", c.admin),
        Some(&c.token),
        StatusCode::FORBIDDEN,
    )
    .await;
}
