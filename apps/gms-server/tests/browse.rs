// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local HTTP contracts for #41 against Jellyfin OpenAPI 12.4.0
//! (https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json).
//! The 400 and 404 problem details follow the Jellyfin 12.4.0 reference run.
//! These tests run against GMS only.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use gms_store::{
    accounts, api_keys,
    catalog::{self, Item},
    sessions::{self, Device},
};
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

#[path = "browse/ancestors.rs"]
mod ancestors;
#[path = "browse/collections.rs"]
mod collections;
#[path = "browse/counts.rs"]
mod counts;
#[path = "browse/display_preferences.rs"]
mod display_preferences;
#[path = "browse/facets.rs"]
mod facets;
#[path = "browse/latest.rs"]
mod latest;
#[path = "browse/playlists.rs"]
mod playlists;
#[path = "browse/selection.rs"]
mod selection;
#[path = "browse/suggestions.rs"]
mod suggestions;
#[path = "browse/views.rs"]
mod views;

async fn send(app: &Router, path: &str, token: Option<&str>) -> Response {
    let mut request = Request::get(path);
    if let Some(token) = token {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{token}""#),
        );
    }
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn get(app: &Router, path: &str, token: Option<&str>, expected: StatusCode) -> Value {
    let response = send(app, path, token).await;
    assert_eq!(response.status(), expected, "GET {path}");
    if matches!(expected, StatusCode::OK | StatusCode::NOT_FOUND) {
        let content_type = response.headers()[header::CONTENT_TYPE].to_str().unwrap();
        assert_eq!(content_type.split(';').next(), Some("application/json"));
    }
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    if expected == StatusCode::NOT_FOUND {
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            problem,
            serde_json::json!({
                "status":404, "title":"Not Found", "type":"https://tools.ietf.org/html/rfc9110#section-15.5.5"
            })
        );
        problem
    } else if expected.is_success() {
        serde_json::from_slice(&bytes).unwrap()
    } else {
        assert!(bytes.is_empty(), "unexpected error content for GET {path}");
        Value::Null
    }
}

async fn token(pool: &PgPool, name: &str) -> String {
    sessions::authenticate(
        pool,
        name,
        "fixture".into(),
        Device {
            id: "reader",
            name: "Tablet",
        },
    )
    .await
    .unwrap()
    .token
}

struct Catalog {
    app: Router,
    admin: Uuid,
    reader: Uuid,
    token: String,
}

impl Catalog {
    async fn new(pool: &PgPool) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let reader = accounts::create_user(pool, admin, "Alex", "fixture".into())
            .await
            .unwrap();
        Self {
            app,
            admin,
            reader,
            token: token(pool, "Alex").await,
        }
    }

    async fn library(&self, pool: &PgPool, kind: &str, name: &str, granted: bool) -> Uuid {
        let id = sqlx::query_scalar("INSERT INTO libraries(kind,name) VALUES ($1,$2) RETURNING id")
            .bind(kind)
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap();
        if granted {
            accounts::set_grant(pool, self.admin, self.reader, id, true)
                .await
                .unwrap();
        }
        id
    }

    async fn read(&self, path: &str) -> Value {
        get(&self.app, path, Some(&self.token), StatusCode::OK).await
    }

    async fn validation_error(&self, path: &str, field: &str, message: &str) {
        let response = send(&self.app, path, Some(&self.token)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json; charset=utf-8"),
            "{path}"
        );
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            problem["type"],
            "https://tools.ietf.org/html/rfc9110#section-15.5.1"
        );
        assert_eq!(problem["title"], "One or more validation errors occurred.");
        assert_eq!(problem["status"], 400);
        assert_eq!(
            problem["errors"],
            serde_json::json!({ (field): [message] }),
            "{path}"
        );
    }
}

async fn playable(pool: &PgPool, library: Uuid, item: Item, name: &str) -> Uuid {
    let mut db = pool.acquire().await.unwrap();
    let root = catalog::register_root(&mut db, library, &format!("/fixture/{library}"))
        .await
        .unwrap();
    let id = catalog::create_item(&mut db, library, item, name)
        .await
        .unwrap();
    let cut = catalog::edition(&mut db, id, "Original").await.unwrap();
    let file = Uuid::new_v4();
    catalog::save_file(&mut db, library, root, file, &format!("{id}.mkv"))
        .await
        .unwrap();
    catalog::link_file(&mut db, cut, file).await.unwrap();
    id
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upcoming_uses_the_episode_schedule_grants_and_page_boundaries(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    get(&c.app, "/Shows/Upcoming", None, StatusCode::UNAUTHORIZED).await;
    assert_eq!(
        c.read("/Shows/Upcoming?startIndex=5").await,
        serde_json::json!({"Items":[],"StartIndex":5,"TotalRecordCount":0})
    );
    c.validation_error(
        "/Shows/Upcoming?limit=invalid",
        "limit",
        "The value 'invalid' is not valid.",
    )
    .await;
    get(
        &c.app,
        "/Shows/Upcoming?parentId=invalid",
        Some(&c.token),
        StatusCode::BAD_REQUEST,
    )
    .await;

    let library = c.library(&pool, "shows", "Public", true).await;
    let hidden = c.library(&pool, "shows", "Restricted", false).await;
    for lib in [hidden, library] {
        let mut db = pool.acquire().await.unwrap();
        let series_id = catalog::create_item(&mut db, lib, Item::Series, "Dusk")
            .await
            .unwrap();
        let season_id = catalog::create_item(
            &mut db,
            lib,
            Item::Season {
                series_id,
                number: 1,
            },
            "First",
        )
        .await
        .unwrap();
        drop(db);
        for (number, name, when) in [
            (1, "Later", "2099-12-10T00:00:00Z"),
            (2, "Next", "2099-10-10T12:30:01Z"),
            (3, "Yesterday", "2001-02-03T00:00:00Z"),
            (4, "Unknown", ""),
        ] {
            let episode = playable(&pool, lib, Item::Episode { season_id, number }, name).await;
            if !when.is_empty() {
                sqlx::query(
                    "INSERT INTO premieres(item_id,premiere_at) VALUES ($1,$2::text::timestamptz)",
                )
                .bind(episode)
                .bind(when)
                .execute(&pool)
                .await
                .unwrap();
            }
        }
    }
    let first = c.read("/Shows/Upcoming?limit=1&enableUserData=false").await;
    assert_eq!(first["TotalRecordCount"], 2);
    assert_eq!(first["Items"].as_array().unwrap().len(), 1);
    assert_eq!(first["Items"][0]["Name"], "Next");
    assert_eq!(first["Items"][0]["PremiereDate"], "2099-10-10T12:30:01Z");
    assert!(first["Items"][0].get("UserData").is_none());
    let second = c
        .read(&format!("/Shows/Upcoming?parentId={library}&startIndex=1"))
        .await;
    assert_eq!(second["Items"][0]["Name"], "Later");
    assert_eq!(second["Items"][0]["Type"], "Episode");
    assert_eq!(second["StartIndex"], 1);
    assert_eq!(
        c.read(&format!("/Shows/Upcoming?parentId={hidden}")).await["TotalRecordCount"],
        0
    );
    accounts::set_grant(&pool, c.admin, c.reader, library, false)
        .await
        .unwrap();
    assert_eq!(c.read("/Shows/Upcoming").await["TotalRecordCount"], 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_views_match_the_readers_granted_user_views(pool: PgPool) {
    // Plezy 2.26.0 (Linux arm64) requests this path after Quick Connect (#47).
    // Jellyfin 12.4.0 returned identical 200 bodies here and at /UserViews.
    let c = Catalog::new(&pool).await;
    c.library(&pool, "movies", "Cinema", true).await;
    c.library(&pool, "movies", "Private", false).await;
    let shows = c.library(&pool, "shows", "Television", true).await;
    let path = format!("/Users/{}/Views", c.reader.simple());
    let body = async |url: &str| {
        let response = send(&c.app, url, Some(&c.token)).await;
        assert_eq!(response.status(), StatusCode::OK, "GET {url}");
        to_bytes(response.into_body(), 1024 * 1024).await.unwrap()
    };
    let bytes = body(&path).await;
    assert_eq!(bytes, body("/UserViews").await);
    let page: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(page["TotalRecordCount"], 2);
    assert_eq!(page["Items"][0]["CollectionType"], "movies");
    assert_eq!(page["Items"][1]["CollectionType"], "tvshows");

    let page = c
        .read(&format!("{path}?UserId={}&startIndex=1&limit=1", c.reader))
        .await;
    // Both Jellyfin 12.4.0 views routes ignore pagination parameters.
    assert_eq!(page["StartIndex"], 0);
    assert_eq!(page["Items"].as_array().unwrap().len(), 2);
    assert_eq!(page["Items"][1]["Id"], shows.simple().to_string());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_views_require_the_session_owner_in_path_and_query(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let path = format!("/Users/{}/Views", c.reader.simple());
    for spoof in [
        format!("/Users/{}/Views?userId={}", c.admin.simple(), c.reader),
        format!("{path}?UserId={}", c.admin),
    ] {
        get(&c.app, &spoof, Some(&c.token), StatusCode::FORBIDDEN).await;
    }
    let admin = token(&pool, "Robin").await;
    get(&c.app, &path, Some(&admin), StatusCode::FORBIDDEN).await;

    let master = std::sync::Arc::new(api_keys::MasterKey::new([47; 32]));
    api_keys::create(&pool, c.admin, &master, "Fixture")
        .await
        .unwrap();
    let keys = api_keys::list(&pool, c.admin, &master).await.unwrap();
    let library = c.library(&pool, "movies", "Cinema", true).await;
    api_keys::set_catalog_libraries(&pool, c.admin, keys[0].id, &[library])
        .await
        .unwrap();
    let app = c.app.layer(axum::Extension(master));
    get(&app, &path, Some(&keys[0].token), StatusCode::UNAUTHORIZED).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn views_search_and_totals_only_include_granted_movies(pool: PgPool) {
    let catalog = Catalog::new(&pool).await;
    let visible = catalog.library(&pool, "movies", "Cinema", true).await;
    let hidden = catalog.library(&pool, "movies", "Private", false).await;
    let movie = playable(&pool, visible, Item::Movie, "River West").await;
    playable(&pool, hidden, Item::Movie, "River East").await;
    playable(&pool, visible, Item::Movie, "Summit").await;

    let views = catalog.read("/UserViews").await;
    assert_eq!(views["TotalRecordCount"], 1);
    assert_eq!(views["Items"][0]["Id"], visible.simple().to_string());
    assert_eq!(views["Items"][0]["CollectionType"], "movies");

    for (path, key) in [
        ("/Items?searchTerm=River&includeItemTypes=Movie", "Items"),
        ("/Search/Hints?SearchTerm=River", "SearchHints"),
    ] {
        let result = catalog.read(path).await;
        assert_eq!(result["TotalRecordCount"], 1);
        assert_eq!(result[key].as_array().unwrap().len(), 1);
        assert_eq!(result[key][0]["Id"], movie.simple().to_string());
        assert_eq!(result[key][0]["Name"], "River West");
        assert_eq!(result[key][0]["Type"], "Movie");
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn paging_applies_to_root_folders_and_filtered_items_after_grants(pool: PgPool) {
    let catalog = Catalog::new(&pool).await;
    let films = catalog.library(&pool, "movies", "Cinema", true).await;
    let hidden = catalog.library(&pool, "movies", "Animation", false).await;
    let shows = catalog.library(&pool, "shows", "Television", true).await;
    playable(&pool, hidden, Item::Movie, "River A").await;
    playable(&pool, films, Item::Movie, "River B").await;
    playable(&pool, films, Item::Movie, "River C").await;
    let root = catalog.read("/Items/Root").await;
    let root_id = root["Id"].as_str().unwrap();
    let page = catalog
        .read(&format!("/Items?ParentId={root_id}&startIndex=1&Limit=1"))
        .await;
    assert_eq!(page["StartIndex"], 1);
    assert_eq!(page["TotalRecordCount"], 2);
    assert_eq!(page["Items"].as_array().unwrap().len(), 1);
    assert_eq!(page["Items"][0]["Id"], shows.simple().to_string());
    let page = catalog
        .read(&format!(
            "/Items?parentId={films}&StartIndex=1&limit=1&IncludeItemTypes=Movie,Series"
        ))
        .await;
    assert_eq!(page["StartIndex"], 1);
    assert_eq!(page["TotalRecordCount"], 2);
    assert_eq!(page["Items"][0]["Name"], "River C");
    let hints = catalog
        .read("/Search/Hints?searchTerm=River&startIndex=2")
        .await;
    assert_eq!(hints["TotalRecordCount"], 2);
    assert!(hints["SearchHints"].as_array().unwrap().is_empty());
    let hidden = catalog
        .read(&format!("/Items?ParentId={hidden}&Recursive=true"))
        .await;
    assert_eq!(hidden["TotalRecordCount"], 0);
    assert!(hidden["Items"].as_array().unwrap().is_empty());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn first_episodes_of_two_seasons_keep_distinct_ids_and_parents(pool: PgPool) {
    let catalog = Catalog::new(&pool).await;
    let shows = catalog.library(&pool, "shows", "Television", true).await;
    let mut db = pool.acquire().await.unwrap();
    let series_id = catalog::create_item(&mut db, shows, Item::Series, "Harbor")
        .await
        .unwrap();
    let mut episodes = Vec::new();
    for number in [1, 2] {
        let season_id = catalog::create_item(
            &mut db,
            shows,
            Item::Season { series_id, number },
            &format!("Season {number}"),
        )
        .await
        .unwrap();
        let episode = playable(
            &pool,
            shows,
            Item::Episode {
                season_id,
                number: 1,
            },
            "Opening",
        )
        .await;
        episodes.push((season_id, episode));
    }
    drop(db);
    assert_ne!(episodes[0].1, episodes[1].1);
    let seasons = catalog.read(&format!("/Shows/{series_id}/Seasons")).await;
    assert_eq!(seasons["TotalRecordCount"], 2);
    for ((season_id, episode), number) in episodes.into_iter().zip([1, 2]) {
        let season = &seasons["Items"][number - 1];
        assert_eq!(season["Type"], "Season");
        assert_eq!(season["IndexNumber"], number);
        assert_eq!(season["Id"], season_id.simple().to_string());
        assert_eq!(season["SeriesId"], series_id.simple().to_string());
        let details = catalog.read(&format!("/Items/{episode}")).await;
        assert_eq!(details["Id"], episode.simple().to_string());
        assert_eq!(details["Type"], "Episode");
        assert_eq!(details["SeriesName"], "Harbor");
        assert_eq!(details["SeriesId"], series_id.simple().to_string());
        assert_eq!(details["SeasonId"], season_id.simple().to_string());
        assert_eq!(details["ParentId"], season_id.simple().to_string());
        assert_eq!(details["IndexNumber"], 1);
        assert_eq!(details["ParentIndexNumber"], number);
        assert_eq!(details["SortName"], format!("{number:03} - 0001 - Opening"));
        assert_eq!(details["Genres"], serde_json::json!([]));
        for query in [format!("seasonId={season_id}"), format!("Season={number}")] {
            let path = format!("/Shows/{series_id}/Episodes?{query}");
            let result = catalog.read(&path).await;
            assert_eq!(result["TotalRecordCount"], 1);
            assert!(result["Items"][0].get("Genres").is_none());
            assert!(result["Items"][0].get("SortName").is_none());
            let mut projected = details.clone();
            projected.as_object_mut().unwrap().remove("Genres");
            projected.as_object_mut().unwrap().remove("SortName");
            assert_eq!(result["Items"][0], projected);
            let with_fields = catalog
                .read(&format!("{path}&Fields=SortName,Genres"))
                .await;
            assert_eq!(with_fields["Items"][0], details);
        }
    }
    accounts::set_grant(&pool, catalog.admin, catalog.reader, shows, false)
        .await
        .unwrap();
    for path in [
        format!("/Items/{series_id}"),
        format!("/Shows/{series_id}/Episodes"),
        format!("/Shows/{series_id}/Seasons"),
    ] {
        get(
            &catalog.app,
            &path,
            Some(&catalog.token),
            StatusCode::NOT_FOUND,
        )
        .await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn direct_item_requests_cannot_distinguish_missing_and_forbidden_items(pool: PgPool) {
    let catalog = Catalog::new(&pool).await;
    let hidden = catalog.library(&pool, "movies", "Private", false).await;
    let film = playable(&pool, hidden, Item::Movie, "River East").await;
    for id in [film, hidden, Uuid::nil()] {
        get(
            &catalog.app,
            &format!("/Items/{id}"),
            Some(&catalog.token),
            StatusCode::NOT_FOUND,
        )
        .await;
    }
    let path = format!("/Items/{film}");
    accounts::set_grant(&pool, catalog.admin, catalog.reader, hidden, true)
        .await
        .unwrap();
    assert_eq!(catalog.read(&path).await["Name"], "River East");
    accounts::set_grant(&pool, catalog.admin, catalog.reader, hidden, false)
        .await
        .unwrap();
    get(
        &catalog.app,
        &path,
        Some(&catalog.token),
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn root_and_grouping_options_expose_granted_views_but_media_folders_require_elevation(
    pool: PgPool,
) {
    let catalog = Catalog::new(&pool).await;
    let shows = catalog.library(&pool, "shows", "Television", true).await;
    catalog.library(&pool, "movies", "Cinema", false).await;
    let root = catalog.read("/Items/Root").await;
    assert_eq!(root["Type"], "UserRootFolder");
    assert_eq!(root["IsFolder"], true);
    let root_id = root["Id"].as_str().unwrap();
    let views = catalog
        .read(&format!("/UserViews?UserId={}", catalog.reader.simple()))
        .await;
    assert_eq!(views["Items"][0]["ParentId"], root_id);
    assert_eq!(views["Items"][0]["CollectionType"], "tvshows");
    assert_eq!(
        catalog.read(&format!("/Items?ParentId={root_id}")).await,
        views
    );
    assert_eq!(
        catalog.read(&format!("/Items/{shows}")).await,
        views["Items"][0]
    );
    assert_eq!(
        catalog.read("/UserViews/GroupingOptions").await,
        serde_json::json!([
            {"Id": shows.simple().to_string(), "Name": "Television"}
        ])
    );
    get(
        &catalog.app,
        "/Library/MediaFolders",
        Some(&catalog.token),
        StatusCode::FORBIDDEN,
    )
    .await;
    let admin = token(&pool, "Robin").await;
    let folders = get(
        &catalog.app,
        "/Library/MediaFolders",
        Some(&admin),
        StatusCode::OK,
    )
    .await;
    assert_eq!(folders["TotalRecordCount"], 2);
    assert_eq!(folders["Items"][0]["Name"], "Cinema");
    assert_eq!(folders["Items"][1]["Name"], "Television");
    assert_eq!(folders["Items"][1]["Type"], "CollectionFolder");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn catalog_validation_reports_the_rejected_field_only_after_login(pool: PgPool) {
    let catalog = Catalog::new(&pool).await;
    for (path, field) in [
        ("/Items?limit=wrong", "limit"),
        ("/Shows/NextUp?limit=wrong", "limit"),
        ("/Shows/Upcoming?limit=wrong", "limit"),
        ("/Items/wrong", "itemId"),
        ("/Shows/wrong/Episodes", "seriesId"),
        ("/Shows/wrong/Seasons", "seriesId"),
        ("/Library/MediaFolders?isHidden=wrong", "isHidden"),
        ("/Items/Root?userId=wrong", "userId"),
        ("/UserViews?userId=wrong", "userId"),
        ("/Users/wrong/Views", "userId"),
        ("/UserViews/GroupingOptions?userId=wrong", "userId"),
    ] {
        get(&catalog.app, path, None, StatusCode::UNAUTHORIZED).await;
        catalog
            .validation_error(path, field, "The value 'wrong' is not valid.")
            .await;
    }
    let path = "/Search/Hints";
    get(&catalog.app, path, None, StatusCode::UNAUTHORIZED).await;
    catalog
        .validation_error(path, "searchTerm", "The searchTerm field is required.")
        .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn every_route_requires_a_session_and_rejects_malformed_input(pool: PgPool) {
    let catalog = Catalog::new(&pool).await;
    let unknown = Uuid::nil();
    for path in [
        "/UserViews".into(),
        "/UserViews/GroupingOptions".into(),
        "/Library/MediaFolders".into(),
        "/Items/Root".into(),
        "/Items".into(),
        format!("/Items/{unknown}"),
        "/Search/Hints".into(),
        format!("/Shows/{unknown}/Seasons"),
        format!("/Shows/{unknown}/Episodes"),
    ] {
        let normal = if path == "/Search/Hints" {
            "/Search/Hints?searchTerm=River"
        } else {
            &path
        };
        get(&catalog.app, normal, None, StatusCode::UNAUTHORIZED).await;
        let spoof = format!("{path}?userId={}", catalog.admin);
        get(
            &catalog.app,
            &spoof,
            Some(&catalog.token),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    for (path, field, value) in [
        ("/UserViews?userId=invalid", "userId", "invalid"),
        (
            "/UserViews/GroupingOptions?UserId=invalid",
            "userId",
            "invalid",
        ),
        (
            "/Library/MediaFolders?isHidden=invalid",
            "isHidden",
            "invalid",
        ),
        ("/Items/Root?userId=invalid", "userId", "invalid"),
        (
            &format!("/Items/{unknown}?UserId=invalid"),
            "userId",
            "invalid",
        ),
        (
            &format!("/Shows/{unknown}/Seasons?userId=invalid"),
            "userId",
            "invalid",
        ),
        ("/Items?StartIndex=2147483648", "startIndex", "2147483648"),
        ("/Items/not-a-uuid", "itemId", "not-a-uuid"),
        ("/Items/a%20b", "itemId", "a b"),
        ("/Shows/bad/Seasons", "seriesId", "bad"),
        ("/Shows/bad/Episodes", "seriesId", "bad"),
    ] {
        catalog
            .validation_error(path, field, &format!("The value '{value}' is not valid."))
            .await;
    }
    catalog
        .validation_error(
            "/Search/Hints?searchTerm=%20",
            "searchTerm",
            "The searchTerm field is required.",
        )
        .await;
    for path in [
        "/Items?limit=-1",
        &format!("/Shows/{unknown}/Episodes?SeasonId=invalid"),
        "/Items?parentId=not-a-uuid",
        "/Items?IncludeItemTypes=Invalid",
        "/Items?SearchTerm=%00",
        "/Items?Recursive=no",
        "/Items?IsFavorite=invalid",
        "/Items?Filters=IsFavorite&isFavorite=false",
    ] {
        get(
            &catalog.app,
            path,
            Some(&catalog.token),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    for route in ["Episodes", "Seasons"] {
        get(
            &catalog.app,
            &format!("/Shows/{unknown}/{route}"),
            Some(&catalog.token),
            StatusCode::NOT_FOUND,
        )
        .await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn collection_parent_excludes_unavailable_members_before_paging_and_count(pool: PgPool) {
    use gms_store::collections::{self as sets, Change};
    let c = Catalog::new(&pool).await;
    let visible = c.library(&pool, "movies", "Films", true).await;
    let private = c.library(&pool, "movies", "Unshared", false).await;
    let first = playable(&pool, visible, Item::Movie, "Indigo").await;
    let second = playable(&pool, visible, Item::Movie, "Azure").await;
    let hidden = playable(&pool, private, Item::Movie, "Amber").await;
    playable(&pool, visible, Item::Movie, "Not a member").await;
    let set = sets::create(
        &pool,
        c.admin,
        "Practice films",
        &[hidden, first, second],
        false,
    )
    .await
    .unwrap();
    let path = format!("/Items?parentId={set}&limit=1");
    let page = c.read(&path).await;
    assert_eq!(page["TotalRecordCount"], 2);
    assert_eq!(page["Items"][0]["Name"], "Indigo");
    assert_eq!(
        c.read(&format!("{path}&startIndex=1")).await["Items"][0]["Name"],
        "Azure"
    );
    let sorted = c
        .read(&format!("{path}&recursive=true&sortBy=SortName"))
        .await;
    assert_eq!(sorted["Items"][0]["Name"], "Azure");
    assert_eq!(sorted["TotalRecordCount"], 2);
    sets::change(&pool, c.admin, set, &[first], Change::Remove)
        .await
        .unwrap();
    let page = c.read(&path).await;
    assert_eq!(page["TotalRecordCount"], 1);
    assert_eq!(page["Items"][0]["Name"], "Azure");
    assert_eq!(c.read(&format!("/Items/{first}")).await["Name"], "Indigo");
    accounts::set_grant(&pool, c.admin, c.reader, visible, false)
        .await
        .unwrap();
    assert_eq!(c.read(&path).await["TotalRecordCount"], 0);
}
