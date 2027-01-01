// SPDX-License-Identifier: AGPL-3.0-or-later

//! GetLatestMedia, Jellyfin OpenAPI 12.4.0. Grouping and ChildCount
//! follow the unmodified reference server with synthetic movies and episodes.

use super::{Catalog, Item, PgPool, StatusCode, Uuid, accounts, catalog, get, playable};
use gms_store::user_data::{self, Update};
use serde_json::{Value, json};

async fn import(pool: &PgPool, library: Uuid, item: Item, name: &str, day: i32) -> Uuid {
    let id = playable(pool, library, item, name).await;
    let saved = sqlx::query(
        "UPDATE media_files f SET imported_at = '2026-01-01T00:00:00Z'::timestamptz + make_interval(days => $2)
         FROM gms_active_files a JOIN editions e ON e.id = a.edition_id
         WHERE f.id = a.file_id AND e.item_id = $1",
    )
    .bind(id)
    .bind(day)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(saved.rows_affected(), 1);
    id
}

fn names(rows: &Value) -> Vec<&str> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| row["Name"].as_str().unwrap())
        .collect()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn latest_groups_only_multiple_episodes_in_the_selected_window(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let films = c.library(&pool, "movies", "Cinema", true).await;
    let shows = c.library(&pool, "shows", "Television", true).await;
    let film = import(&pool, films, Item::Movie, "Valley", 1).await;
    let mut db = pool.acquire().await.unwrap();
    let series_id = catalog::create_item(&mut db, shows, Item::Series, "Harbor")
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
    let episode = |number| Item::Episode { season_id, number };
    let sunset = import(&pool, shows, episode(2), "Sunset", 4).await;
    let recent = c.read("/Items/Latest").await;
    assert_eq!(recent.as_array().unwrap().len(), 2);
    assert_eq!(recent[0]["Type"], "Episode");
    assert_eq!(recent[0]["Id"], sunset.simple().to_string());
    assert!(recent[0].get("ChildCount").is_none());
    assert_eq!(recent[1]["Id"], film.simple().to_string());

    import(&pool, films, Item::Movie, "Amber", 3).await;
    import(&pool, films, Item::Movie, "Brook", 2).await;
    let noon = import(&pool, shows, episode(1), "Noon", 5).await;
    let grouped = c.read("/Items/Latest").await;
    assert_eq!(names(&grouped), ["Harbor", "Amber", "Brook", "Valley"]);
    assert_eq!(grouped[0]["Type"], "Series");
    assert_eq!(grouped[0]["Id"], series_id.simple().to_string());
    assert_eq!(grouped[0]["ChildCount"], 2);
    assert!(grouped[1].get("ChildCount").is_none());
    for query in [
        "IncludeItemTypes=Season,Movie",
        "includeItemTypes=Movie&includeItemTypes=season&IncludeItemTypes=Movie",
    ] {
        let selection = c.read(&format!("/Items/Latest?{query}")).await;
        assert_eq!(
            names(&selection),
            ["First", "Amber", "Brook", "Valley"],
            "{query}"
        );
    }
    let episodes = "/Items/Latest?includeItemTypes=Episode";
    assert_eq!(c.read(episodes).await, json!([grouped[0]]));
    let separate = c.read(&format!("{episodes}&groupItems=false")).await;
    assert_eq!(separate.as_array().unwrap().len(), 2);
    assert_eq!(separate[0]["Id"], noon.simple().to_string());
    assert_eq!(separate[1]["Id"], sunset.simple().to_string());
    assert!(separate[0].get("ChildCount").is_none());
    assert_eq!(
        c.read(&format!("{episodes}&limit=1")).await,
        json!([separate[0]])
    );
    for parent in [shows, series_id, season_id] {
        let query = format!("/Items/Latest?parentId={parent}&GroupItems=false");
        assert_eq!(c.read(&query).await, separate);
    }
    for (kind, id) in [("Series", series_id), ("Season", season_id)] {
        let rows = c
            .read(&format!("/Items/Latest?IncludeItemTypes={kind}"))
            .await;
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["Id"], id.simple().to_string());
        assert!(rows[0].get("ChildCount").is_none());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn latest_rechecks_grants_and_played_state_with_application_keys_enabled(pool: PgPool) {
    let mut c = Catalog::new(&pool).await;
    let master = std::sync::Arc::new(gms_store::api_keys::MasterKey::new([11; 32]));
    c.app = c.app.layer(axum::Extension(master));
    let films = c.library(&pool, "movies", "Cinema", true).await;
    let private = c.library(&pool, "movies", "Private", false).await;
    let film = import(&pool, films, Item::Movie, "Valley", 1).await;
    import(&pool, private, Item::Movie, "Snow", 2).await;
    let played = "/Items/Latest?isPlayed=true";
    assert_eq!(c.read(played).await, json!([]));
    let unseen = c.read("/Items/Latest?IsPlayed=false&Limit=1").await;
    assert_eq!(unseen[0]["Id"], film.simple().to_string());
    assert_eq!(unseen[0]["UserData"]["Played"], false);
    user_data::update(
        &pool,
        c.reader,
        film,
        Update {
            played: Some(true),
            ..Update::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(c.read("/Items/Latest?isPlayed=false").await, json!([]));
    let watched = c.read(played).await;
    assert_eq!(watched.as_array().unwrap().len(), 1);
    assert_eq!(watched[0]["UserData"]["Played"], true);
    let no_data = c.read("/Items/Latest?enableUserData=false").await;
    assert_eq!(no_data[0]["Id"], film.simple().to_string());
    assert!(no_data[0].get("UserData").is_none());
    assert_eq!(
        c.read("/Items/Latest?includeItemTypes=Audio").await,
        json!([])
    );
    assert_eq!(c.read("/Items/Latest?limit=0").await, json!([]));
    accounts::set_grant(&pool, c.admin, c.reader, films, false)
        .await
        .unwrap();
    assert_eq!(c.read("/Items/Latest").await, json!([]));
    assert_eq!(c.read(played).await, json!([]));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn latest_validates_the_request_after_authentication(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    get(&c.app, "/Items/Latest", None, StatusCode::UNAUTHORIZED).await;
    for field in ["limit", "parentId", "isPlayed", "groupItems"] {
        let malformed = format!("/Items/Latest?{field}=invalid");
        get(&c.app, &malformed, None, StatusCode::UNAUTHORIZED).await;
        c.validation_error(&malformed, field, "The value 'invalid' is not valid.")
            .await;
    }
    let spoof = format!("/Items/Latest?userId={}", c.admin);
    get(&c.app, &spoof, Some(&c.token), StatusCode::FORBIDDEN).await;
}
