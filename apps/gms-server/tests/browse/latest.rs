// SPDX-License-Identifier: AGPL-3.0-or-later

//! GetLatestMedia, Jellyfin OpenAPI 12.4.0. Grouping, ChildCount and viewer
//! preferences follow the unmodified reference server with synthetic movies
//! and episodes marked watched through /UserPlayedItems.

use super::{
    Body, Catalog, Item, PgPool, Request, ServiceExt, StatusCode, Uuid, accounts, api_keys,
    catalog, get, header, playable, send, to_bytes, token,
};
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

async fn first_season(pool: &PgPool, shows: Uuid) -> (Uuid, Uuid) {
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
    (series_id, season_id)
}

async fn mark_played(pool: &PgPool, user: Uuid, item: Uuid) {
    user_data::update(
        pool,
        user,
        item,
        Update {
            played: Some(true),
            ..Update::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
}

async fn configure(c: &Catalog, settings: Value) {
    let request = Request::post("/Users/Configuration")
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{}""#, c.token),
        )
        .body(Body::from(settings.to_string()))
        .unwrap();
    let response = c.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn latest_hides_played_items_before_limiting_and_grouping_unless_overridden(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let films = c.library(&pool, "movies", "Cinema", true).await;
    let shows = c.library(&pool, "shows", "Television", true).await;
    let (_, season_id) = first_season(&pool, shows).await;
    let episode = |number| Item::Episode { season_id, number };
    import(&pool, films, Item::Movie, "Valley", 1).await;
    import(&pool, shows, episode(1), "Dawn", 2).await;
    let sunset = import(&pool, shows, episode(2), "Sunset", 3).await;
    let gold = import(&pool, films, Item::Movie, "Gold", 4).await;
    mark_played(&pool, c.reader, gold).await;
    mark_played(&pool, c.reader, sunset).await;

    let path = format!("/Users/{}/Items/Latest", c.reader.simple());
    assert_eq!(
        names(&c.read("/Items/Latest?Limit=2").await),
        ["Dawn", "Valley"]
    );
    assert_eq!(
        names(&c.read(&format!("{path}?ParentId={films}")).await),
        ["Valley"]
    );
    let separate = format!("{path}?ParentId={shows}&GroupItems=false");
    assert_eq!(names(&c.read(&separate).await), ["Dawn"]);
    assert_eq!(
        names(&c.read("/Items/Latest?IsPlayed=true").await),
        ["Gold", "Sunset"]
    );

    configure(&c, json!({"HidePlayedInLatest":false})).await;
    let all = c.read(&path).await;
    assert_eq!(names(&all), ["Gold", "Harbor", "Valley"]);
    assert_eq!(all[1]["ChildCount"], 2);
    assert_eq!(names(&c.read(&separate).await), ["Sunset", "Dawn"]);
    assert_eq!(
        names(&c.read("/Items/Latest?IsPlayed=true").await),
        ["Gold", "Sunset"]
    );
    assert_eq!(
        names(&c.read("/Items/Latest?IsPlayed=false").await),
        ["Dawn", "Valley"]
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn latest_excludes_libraries_only_from_the_viewers_global_feed(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let films = c.library(&pool, "movies", "Cinema", true).await;
    let shows = c.library(&pool, "shows", "Television", true).await;
    let (_, season_id) = first_season(&pool, shows).await;
    let episode = Item::Episode {
        season_id,
        number: 1,
    };
    import(&pool, shows, episode, "Dawn", 1).await;
    let gold = import(&pool, films, Item::Movie, "Gold", 2).await;
    mark_played(&pool, c.reader, gold).await;
    configure(
        &c,
        json!({
            "HidePlayedInLatest":false,
            "LatestItemsExcludes":[films.simple()],
            "MyMediaExcludes":[shows.simple()]
        }),
    )
    .await;

    let path = format!("/Users/{}/Items/Latest", c.reader.simple());
    assert_eq!(names(&c.read("/Items/Latest?Limit=1").await), ["Dawn"]);
    assert_eq!(c.read(&format!("{path}?IsPlayed=true")).await, json!([]));
    let scoped = format!("{path}?ParentId={films}");
    assert_eq!(names(&c.read(&scoped).await), ["Gold"]);
    let admin = token(&pool, "Robin").await;
    let other = get(&c.app, "/Items/Latest", Some(&admin), StatusCode::OK).await;
    assert_eq!(names(&other), ["Gold", "Dawn"]);
    accounts::set_grant(&pool, c.admin, c.reader, films, false)
        .await
        .unwrap();
    assert_eq!(c.read(&scoped).await, json!([]));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_latest_matches_each_granted_library_and_rechecks_access(pool: PgPool) {
    // Plezy 2.26.0 (Linux arm64) sends this query after Quick Connect.
    // Jellyfin 12.4.0 returned identical 200 bodies on both paths for each library.
    let c = Catalog::new(&pool).await;
    let films = c.library(&pool, "movies", "Cinema", true).await;
    let shows = c.library(&pool, "shows", "Television", true).await;
    import(&pool, films, Item::Movie, "Valley", 1).await;
    let (_, season_id) = first_season(&pool, shows).await;
    let episode = Item::Episode {
        season_id,
        number: 1,
    };
    import(&pool, shows, episode, "Sunset", 2).await;

    let path = format!("/Users/{}/Items/Latest", c.reader.simple());
    let body = async |url: &str| {
        let response = send(&c.app, url, Some(&c.token)).await;
        assert_eq!(response.status(), StatusCode::OK, "GET {url}");
        to_bytes(response.into_body(), 1024 * 1024).await.unwrap()
    };
    for library in [films, shows] {
        let query = format!(
            "Limit=10&ParentId={}&Fields=Overview,MediaSources&\
             EnableImageTypes=Primary,Logo,Backdrop&ImageTypeLimit=1",
            library.simple()
        );
        let bytes = body(&format!("{path}?{query}")).await;
        assert_eq!(bytes, body(&format!("/Items/Latest?{query}")).await);
        let rows: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["Type"] == "Movie", library == films);
    }

    let both = format!(
        "{path}?UserId={}&IncludeItemTypes=Season&IncludeItemTypes=Movie",
        c.reader
    );
    assert_eq!(names(&c.read(&both).await), ["First", "Valley"]);
    accounts::set_grant(&pool, c.admin, c.reader, films, false)
        .await
        .unwrap();
    assert_eq!(names(&c.read(&both).await), ["First"]);
    assert_eq!(c.read(&format!("{path}?ParentId={films}")).await, json!([]));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_latest_requires_the_session_owner_in_path_and_query(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let path = format!("/Users/{}/Items/Latest", c.reader.simple());
    get(&c.app, &path, None, StatusCode::UNAUTHORIZED).await;
    for spoof in [
        format!(
            "/Users/{}/Items/Latest?userId={}",
            c.admin.simple(),
            c.reader
        ),
        format!("{path}?UserId={}", c.admin),
    ] {
        get(&c.app, &spoof, Some(&c.token), StatusCode::FORBIDDEN).await;
    }
    let admin = token(&pool, "Robin").await;
    get(&c.app, &path, Some(&admin), StatusCode::FORBIDDEN).await;
    for (malformed, field) in [
        ("/Users/invalid/Items/Latest".to_owned(), "userId"),
        (format!("{path}?UserId=invalid"), "userId"),
        (format!("{path}?ParentId=invalid"), "parentId"),
        (format!("{path}?GroupItems=invalid"), "groupItems"),
    ] {
        get(&c.app, &malformed, None, StatusCode::UNAUTHORIZED).await;
        c.validation_error(&malformed, field, "The value 'invalid' is not valid.")
            .await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_latest_rejects_a_key_granted_access_to_the_same_inventory(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let library = c.library(&pool, "movies", "Cinema", true).await;
    let master = std::sync::Arc::new(api_keys::MasterKey::new([47; 32]));
    api_keys::create(&pool, c.admin, &master, "Fixture")
        .await
        .unwrap();
    let keys = api_keys::list(&pool, c.admin, &master).await.unwrap();
    api_keys::set_catalog_libraries(&pool, c.admin, keys[0].id, &[library])
        .await
        .unwrap();
    let app = c.app.layer(axum::Extension(master));
    let path = format!("/Items/Latest?ParentId={library}");
    let key = Some(keys[0].token.as_str());
    get(&app, &path, key, StatusCode::OK).await;
    let personal = format!("/Users/{}{path}", c.reader.simple());
    get(&app, &personal, Some(&c.token), StatusCode::OK).await;
    get(&app, &personal, key, StatusCode::UNAUTHORIZED).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn scoped_latest_groups_a_single_episode_without_the_global_count(pool: PgPool) {
    // Jellyfin 12.4.0 groups within the requested TV parent even if only
    // one import is present. The same episode remains ungrouped globally.
    let c = Catalog::new(&pool).await;
    let shows = c.library(&pool, "shows", "Television", true).await;
    let (series_id, season_id) = first_season(&pool, shows).await;
    let episode = |number| Item::Episode { season_id, number };
    import(&pool, shows, episode(1), "Dawn", 1).await;
    assert_eq!(names(&c.read("/Items/Latest").await), ["Dawn"]);
    for parent in [shows, series_id, season_id] {
        let path = format!("/Users/{}/Items/Latest?ParentId={parent}&Limit=1", c.reader);
        let series = c.read(&path).await;
        assert_eq!(names(&series), ["Harbor"]);
        assert_eq!(series[0]["Type"], "Series");
        assert!(series[0].get("ChildCount").is_none());
        assert_eq!(
            names(&c.read(&format!("{path}&GroupItems=false")).await),
            ["Dawn"]
        );
        assert_eq!(
            c.read(&format!("{path}&IncludeItemTypes=Series")).await,
            json!([])
        );
    }

    import(&pool, shows, episode(2), "Dusk", 2).await;
    let path = format!("/Items/Latest?ParentId={shows}");
    let grouped = c.read(&path).await;
    assert_eq!(names(&grouped), ["Harbor"]);
    assert!(grouped[0].get("ChildCount").is_none());
    assert_eq!(
        names(&c.read(&format!("{path}&GroupItems=false")).await),
        ["Dusk", "Dawn"]
    );
    assert_eq!(c.read("/Items/Latest").await[0]["ChildCount"], 2);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn latest_groups_only_multiple_episodes_in_the_selected_window(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let films = c.library(&pool, "movies", "Cinema", true).await;
    let shows = c.library(&pool, "shows", "Television", true).await;
    let film = import(&pool, films, Item::Movie, "Valley", 1).await;
    let (series_id, season_id) = first_season(&pool, shows).await;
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
    mark_played(&pool, c.reader, film).await;
    assert_eq!(c.read("/Items/Latest?isPlayed=false").await, json!([]));
    let watched = c.read(played).await;
    assert_eq!(watched.as_array().unwrap().len(), 1);
    assert_eq!(watched[0]["UserData"]["Played"], true);
    assert_eq!(
        c.read("/Items/Latest?enableUserData=false").await,
        json!([])
    );
    let no_data = c
        .read("/Items/Latest?isPlayed=true&enableUserData=false")
        .await;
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
