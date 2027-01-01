// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local HTTP contracts for #44, based on the Jellyfin OpenAPI 12.4.0
//! UserItemDataDto and UpdateUserItemDataDto schemas at
//! https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json.
//! Repeat, undo and validation responses use the Jellyfin 12.4.0 reference
//! run with synthetic accounts. Server-specific trace IDs are omitted.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use gms_store::{
    accounts,
    catalog::{self, Item},
    sessions::{self, Device, Login},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

async fn send(
    app: &Router,
    login: Option<&Login>,
    method: &str,
    path: &str,
    json_body: Option<String>,
) -> Response {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(login) = login {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{}""#, login.token),
        );
    }
    let body = if let Some(body) = json_body {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(body)
    } else {
        Body::empty()
    };
    app.clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap()
}

async fn request(
    app: &Router,
    login: Option<&Login>,
    method: &str,
    path: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> Value {
    let response = send(app, login, method, path, body.map(|v| v.to_string())).await;
    assert_eq!(response.status(), expected, "{method} {path}");
    if expected == StatusCode::UNAUTHORIZED {
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "0");
    }
    if expected == StatusCode::OK {
        let content_type = response.headers()[header::CONTENT_TYPE].to_str().unwrap();
        assert_eq!(content_type.split(';').next(), Some("application/json"));
    }
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    if expected == StatusCode::OK {
        serde_json::from_slice(&bytes).unwrap()
    } else {
        assert!(bytes.is_empty(), "unexpected body for {method} {path}");
        Value::Null
    }
}

async fn assert_problem(response: Response, status: StatusCode, expected: Value) {
    assert_eq!(response.status(), status);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/json; charset=utf-8"
    );
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), expected);
}

async fn login(pool: &PgPool, name: &str) -> Login {
    sessions::authenticate(
        pool,
        name,
        "fixture".into(),
        Device {
            id: "tablet",
            name: "Screen",
        },
    )
    .await
    .unwrap()
}

struct Fixture {
    app: Router,
    a: Login,
    b: Login,
    library: Uuid,
    item: Uuid,
    file: Uuid,
}

impl Fixture {
    async fn new(pool: &PgPool, kind: &str) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let reader = accounts::create_user(pool, admin, "Alex", "fixture".into())
            .await
            .unwrap();
        let a = login(pool, "Alex").await;
        let b = login(pool, "Robin").await;
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(kind,name) VALUES ($1,'Library') RETURNING id",
        )
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap();
        accounts::set_grant(pool, admin, reader, library, true)
            .await
            .unwrap();
        let mut db = pool.acquire().await.unwrap();
        let root = catalog::register_root(&mut db, library, "/fixture")
            .await
            .unwrap();
        let title = match kind {
            "movies" => Item::Movie,
            "shows" => {
                let series_id = catalog::create_item(&mut db, library, Item::Series, "Harbor")
                    .await
                    .unwrap();
                let season_id = catalog::create_item(
                    &mut db,
                    library,
                    Item::Season {
                        series_id,
                        number: 1,
                    },
                    "Season 1",
                )
                .await
                .unwrap();
                Item::Episode {
                    season_id,
                    number: 3,
                }
            }
            _ => panic!("invalid fixture library"),
        };
        let item = catalog::create_item(&mut db, library, title, "Dock")
            .await
            .unwrap();
        let edition = catalog::edition(&mut db, item, "Theatrical").await.unwrap();
        let file = Uuid::new_v4();
        catalog::save_file(&mut db, library, root, file, "Dock.mkv")
            .await
            .unwrap();
        catalog::link_file(&mut db, edition, file).await.unwrap();
        Self {
            app,
            a,
            b,
            library,
            item,
            file,
        }
    }

    async fn call(&self, actor: &Login, method: &str, path: &str) -> Value {
        request(&self.app, Some(actor), method, path, None, StatusCode::OK).await
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn two_favorite_marks_add_one_movie_only_to_the_acting_account(pool: PgPool) {
    let f = Fixture::new(&pool, "movies").await;
    let before = f.call(&f.a, "GET", "/Items?isFavorite=true").await;
    assert_eq!(before["TotalRecordCount"], 0);
    let path = format!("/UserFavoriteItems/{}", f.item.simple());
    for _ in 0..2 {
        let result = f.call(&f.a, "POST", &path).await;
        assert_eq!(result["ItemId"], f.item.simple().to_string());
        assert_eq!(result["IsFavorite"], true);
        assert_eq!(result["Played"], false);
        assert_eq!(result["PlaybackPositionTicks"], 0);
        assert_eq!(result["PlayCount"], 0);
        assert!(result["Key"].is_string());
    }
    for query in ["IsFavorite=true", "filters=IsFavorite"] {
        let path = format!("/Items?{query}");
        let ours = f.call(&f.a, "GET", &path).await;
        assert_eq!(ours["TotalRecordCount"], 1);
        assert_eq!(ours["Items"].as_array().unwrap().len(), 1);
        assert_eq!(ours["Items"][0]["Id"], f.item.simple().to_string());
        assert_eq!(ours["Items"][0]["UserData"]["IsFavorite"], true);
        let theirs = f.call(&f.b, "GET", &path).await;
        assert_eq!(theirs["TotalRecordCount"], 0);
        assert!(theirs["Items"].as_array().unwrap().is_empty());
    }
    let non_favorites = f.call(&f.a, "GET", "/Items?isFavorite=false").await;
    assert_eq!(non_favorites["TotalRecordCount"], 0);
    let hidden = f.call(&f.a, "GET", "/Items?enableUserData=false").await;
    assert!(hidden["Items"][0].get("UserData").is_none());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn unmarking_an_episode_preserves_the_other_accounts_played_status(pool: PgPool) {
    let f = Fixture::new(&pool, "shows").await;
    let path = format!("/UserPlayedItems/{}", f.item);
    let read = format!("/UserItems/{}/UserData", f.item);
    let details = format!("/Items/{}", f.item);
    for actor in [&f.a, &f.b] {
        for _ in 0..2 {
            let marked = f.call(actor, "POST", &path).await;
            assert_eq!(marked["Played"], true);
            assert_eq!(marked["PlayCount"], 1);
        }
    }
    let unmarked = f.call(&f.a, "DELETE", &path).await;
    assert_eq!(unmarked["Played"], false);
    assert_eq!(unmarked["PlayCount"], 0);
    for (actor, seen) in [(&f.a, false), (&f.b, true)] {
        let data = f.call(actor, "GET", &read).await;
        assert_eq!(data["Played"], seen);
        assert_eq!(f.call(actor, "GET", &details).await["UserData"], data);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn partial_updates_and_unfavoriting_preserve_unrelated_state_across_restart(pool: PgPool) {
    let f = Fixture::new(&pool, "movies").await;
    let data = format!(
        "/UserItems/{}/UserData?userId={}",
        f.item, f.a.session.user_id
    );
    for body in [
        json!({"isFavorite":true}),
        json!({"Played":true,"ItemId":f.item}),
    ] {
        request(
            &f.app,
            Some(&f.a),
            "POST",
            &data,
            Some(body),
            StatusCode::OK,
        )
        .await;
    }
    let saved = f.call(&f.a, "GET", &data).await;
    assert_eq!(saved["Played"], true);
    assert_eq!(saved["IsFavorite"], true);
    let favorites = format!("/UserFavoriteItems/{}", f.item);
    let removed = f.call(&f.a, "DELETE", &favorites).await;
    assert_eq!(removed["IsFavorite"], false);
    assert_eq!(removed["Played"], true);
    let restarted = gms_server::router(pool).await.unwrap();
    let result = request(&restarted, Some(&f.a), "GET", &data, None, StatusCode::OK).await;
    assert_eq!(result, removed);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn every_user_data_route_is_session_bound_and_checks_access_and_identifiers(pool: PgPool) {
    let f = Fixture::new(&pool, "movies").await;
    accounts::set_grant(
        &pool,
        f.b.session.user_id,
        f.a.session.user_id,
        f.library,
        false,
    )
    .await
    .unwrap();
    for (method, template, body) in [
        ("POST", "/UserPlayedItems/{id}", None),
        ("DELETE", "/UserPlayedItems/{id}", None),
        ("POST", "/UserFavoriteItems/{id}", None),
        ("DELETE", "/UserFavoriteItems/{id}", None),
        ("GET", "/UserItems/{id}/UserData", None),
        (
            "POST",
            "/UserItems/{id}/UserData",
            Some(json!({"Played":true})),
        ),
    ] {
        let path = template.replace("{id}", &f.item.to_string());
        request(
            &f.app,
            None,
            method,
            &path,
            body.clone(),
            StatusCode::UNAUTHORIZED,
        )
        .await;
        let spoof = format!("{path}?UserId={}", f.b.session.user_id);
        request(
            &f.app,
            Some(&f.a),
            method,
            &spoof,
            body.clone(),
            StatusCode::FORBIDDEN,
        )
        .await;
        let invalid = template.replace("{id}", "wrong");
        let response = send(
            &f.app,
            Some(&f.a),
            method,
            &invalid,
            body.as_ref().map(Value::to_string),
        )
        .await;
        assert_problem(
            response,
            StatusCode::BAD_REQUEST,
            json!({
                "type":"https://tools.ietf.org/html/rfc9110#section-15.5.1",
                "title":"One or more validation errors occurred.",
                "status":400,
                "errors":{"itemId":["The value 'wrong' is not valid."]}
            }),
        )
        .await;
        request(
            &f.app,
            Some(&f.a),
            method,
            &path,
            body,
            StatusCode::NOT_FOUND,
        )
        .await;
    }
    let path = format!("/UserItems/{}/UserData", f.item);
    let owner = Some(&f.b);
    for body in [
        json!({}),
        json!({"Played":"false"}),
        json!({"Played":true, "itemId":Uuid::nil()}),
    ] {
        request(
            &f.app,
            owner,
            "POST",
            &path,
            Some(body),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let body = json!({"userId":f.a.session.user_id,"Played":true});
    request(
        &f.app,
        owner,
        "POST",
        &path,
        Some(body),
        StatusCode::FORBIDDEN,
    )
    .await;
    let saved = f.call(&f.b, "GET", &path).await;
    assert_eq!(saved["Played"], false);
    assert_eq!(saved["IsFavorite"], false);
    let entries: i64 = sqlx::query_scalar("SELECT count(*) FROM user_item_data")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(entries, 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn missing_user_data_json_body_returns_both_required_field_errors(pool: PgPool) {
    let f = Fixture::new(&pool, "movies").await;
    let path = format!("/UserItems/{}/UserData", f.item);
    let saved = f
        .call(&f.a, "POST", &format!("/UserPlayedItems/{}", f.item))
        .await;
    let response = send(&f.app, Some(&f.a), "POST", &path, Some(String::new())).await;
    assert_problem(
        response,
        StatusCode::BAD_REQUEST,
        json!({
            "type":"https://tools.ietf.org/html/rfc9110#section-15.5.1",
            "title":"One or more validation errors occurred.",
            "status":400,
            "errors":{
                "":["A non-empty request body is required."],
                "userDataDto":["The userDataDto field is required."]
            }
        }),
    )
    .await;
    let malformed = send(&f.app, Some(&f.a), "POST", &path, Some("{".into())).await;
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    assert!(
        to_bytes(malformed.into_body(), 4096)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(f.call(&f.a, "GET", &path).await, saved);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn update_checks_auth_before_media_type_and_media_type_before_id(pool: PgPool) {
    let f = Fixture::new(&pool, "movies").await;
    let path = format!("/UserItems/{}/UserData", f.item);
    let saved = f
        .call(&f.a, "POST", &format!("/UserFavoriteItems/{}", f.item))
        .await;
    for uri in [path.as_str(), "/UserItems/wrong/UserData"] {
        request(&f.app, None, "POST", uri, None, StatusCode::UNAUTHORIZED).await;
        let spoof = format!("{uri}?UserId={}", f.b.session.user_id);
        request(
            &f.app,
            Some(&f.a),
            "POST",
            &spoof,
            None,
            StatusCode::FORBIDDEN,
        )
        .await;
        let response = send(&f.app, Some(&f.a), "POST", uri, None).await;
        assert_problem(
            response,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            json!({
                "type":"https://tools.ietf.org/html/rfc9110#section-15.5.16",
                "title":"Unsupported Media Type",
                "status":415
            }),
        )
        .await;
        assert_eq!(f.call(&f.a, "GET", &path).await, saved);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn long_movie_counts_starts_separately_from_watched_status(pool: PgPool) {
    let f = Fixture::new(&pool, "movies").await;
    sqlx::query("UPDATE media_files SET duration_ns=3860000000000 WHERE id=$1")
        .bind(f.file)
        .execute(&pool)
        .await
        .unwrap();
    let data = format!("/UserItems/{}/UserData", f.item);
    let played = format!("/UserPlayedItems/{}", f.item);
    let favorite = format!("/UserFavoriteItems/{}", f.item);
    for (count, watched) in [(1, false), (2, true)] {
        let session = &f.a.session;
        let play = gms_store::progress::reserve(&pool, session.user_id, session.id, f.item)
            .await
            .unwrap();
        let mut event =
            json!({"ItemId":f.item,"PlaySessionId":play,"MediaSourceId":f.file,"PositionTicks":0});
        for path in [
            "/Sessions/Playing",
            "/Sessions/Playing",
            "/Sessions/Playing/Progress",
            "/Sessions/Playing/Stopped",
            "/Sessions/Playing/Stopped",
        ] {
            if !path.ends_with("/Playing") {
                event["PositionTicks"] = json!(19_300_000_000i64);
            }
            request(
                &f.app,
                Some(&f.a),
                "POST",
                path,
                Some(event.clone()),
                StatusCode::NO_CONTENT,
            )
            .await;
            let state = f.call(&f.a, "GET", &data).await;
            assert_eq!(state["PlayCount"], count, "{path}");
            assert_eq!(state["Played"], watched);
            assert!(
                state["LastPlayedDate"]
                    .as_str()
                    .is_some_and(|date| date.ends_with('Z'))
            );
            if !path.ends_with("/Playing") {
                assert_eq!(state["PlayedPercentage"].as_f64(), Some(50.0));
                assert_eq!(state["PlaybackPositionTicks"], 19_300_000_000i64);
            }
        }
        let list = f
            .call(&f.a, "GET", "/UserItems/Resume?mediaTypes=Video")
            .await;
        let row = &list["Items"][0];
        assert_eq!(row["RunTimeTicks"], 38_600_000_000i64);
        assert_eq!(row["UserData"]["PlayCount"], count);
        assert_eq!(row["UserData"]["Played"], watched);
        assert_eq!(row["UserData"]["IsFavorite"], watched);
        assert_eq!(row["UserData"]["PlayedPercentage"].as_f64(), Some(50.0));
        if !watched {
            f.call(&f.a, "POST", &favorite).await;
            f.call(&f.a, "POST", &played).await;
        }
    }
    let other = f.call(&f.b, "GET", &data).await;
    assert_eq!(other["PlayCount"], 0);
    assert!(other.get("LastPlayedDate").is_none());
    let cleared = f.call(&f.a, "DELETE", &played).await;
    assert_eq!(cleared["PlayCount"], 0);
    assert_eq!(cleared["IsFavorite"], true);
    assert_eq!(cleared["PlaybackPositionTicks"], 0);
    assert!(cleared.get("LastPlayedDate").is_none());
    assert!(cleared.get("PlayedPercentage").is_none());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn replaying_the_short_movie_preserves_favorite_and_the_other_viewers_position(pool: PgPool) {
    let f = Fixture::new(&pool, "movies").await;
    // The reference clip runs for two seconds. Stop it halfway through.
    sqlx::query("UPDATE media_files SET duration_ns=2000000000 WHERE id=$1")
        .bind(f.file)
        .execute(&pool)
        .await
        .unwrap();
    let data = format!("/UserItems/{}/UserData", f.item);
    f.call(&f.a, "POST", &format!("/UserPlayedItems/{}", f.item))
        .await;
    f.call(&f.a, "POST", &format!("/UserFavoriteItems/{}", f.item))
        .await;
    for (actor, event, ticks) in [(&f.b, "Progress", 5_000_000), (&f.a, "Stopped", 10_000_000)] {
        let session = &actor.session;
        let play = gms_store::progress::reserve(&pool, session.user_id, session.id, f.item)
            .await
            .unwrap();
        let body = json!({"ItemId":f.item,"PlaySessionId":play,"MediaSourceId":f.file});
        request(
            &f.app,
            Some(actor),
            "POST",
            "/Sessions/Playing",
            Some(body.clone()),
            StatusCode::NO_CONTENT,
        )
        .await;
        let mut report = body;
        report["PositionTicks"] = json!(ticks);
        request(
            &f.app,
            Some(actor),
            "POST",
            &format!("/Sessions/Playing/{event}"),
            Some(report),
            StatusCode::NO_CONTENT,
        )
        .await;
    }
    let ours = f.call(&f.a, "GET", &data).await;
    assert_eq!(ours["IsFavorite"], true);
    assert_eq!(ours["Played"], true);
    assert_eq!(ours["PlayCount"], 2);
    assert_eq!(ours["PlaybackPositionTicks"], 0);
    let theirs = f.call(&f.b, "GET", &data).await;
    assert_eq!(theirs["IsFavorite"], false);
    assert_eq!(theirs["PlaybackPositionTicks"], 5_000_000);
}

// #96 T1. Jellyfin 12.4.0 maps likes to numeric endpoints. Clearing a
// rating removes both fields instead of returning null or a numeric zero.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ratings_are_private_and_have_the_same_value_in_user_data_and_items(pool: PgPool) {
    let f = Fixture::new(&pool, "movies").await;
    let rate = format!("/UserItems/{}/Rating", f.item.simple());
    let data = format!("/UserItems/{}/UserData", f.item);
    let movie = format!("/Items/{}", f.item);
    let list = "/Items?recursive=true&includeItemTypes=Movie";
    for (actor, likes, number) in [(&f.a, true, 10), (&f.b, false, 1)] {
        let response = send(
            &f.app,
            Some(actor),
            "POST",
            &format!("{rate}?likes={likes}"),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let rated: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(rated["Likes"], likes);
        assert_eq!(rated["Rating"], number);
        assert_eq!(rated["ItemId"], f.item.simple().to_string());
        assert_eq!(f.call(actor, "GET", &data).await, rated);
        assert_eq!(f.call(actor, "GET", &movie).await["UserData"], rated);
        assert_eq!(
            f.call(actor, "GET", list).await["Items"][0]["UserData"],
            rated
        );
    }
    for method in ["DELETE", "DELETE", "POST"] {
        if method == "POST" {
            let previous = f.call(&f.a, "POST", &format!("{rate}?Likes=True")).await;
            assert_eq!(previous["Likes"], true);
        }
        let cleared = f.call(&f.a, method, &rate).await;
        assert!(cleared.get("Likes").is_none());
        assert!(cleared.get("Rating").is_none());
        assert_eq!(f.call(&f.a, "GET", &data).await, cleared);
        assert_eq!(
            f.call(&f.a, "GET", list).await["Items"][0]["UserData"],
            cleared
        );
        let other = f.call(&f.b, "GET", &data).await;
        assert_eq!(other["Likes"], false);
        assert_eq!(other["Rating"], 1);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn rating_checks_the_session_and_access_before_writing(pool: PgPool) {
    let f = Fixture::new(&pool, "movies").await;
    let path = format!("/UserItems/{}/Rating", f.item);
    let missing = format!("/UserItems/{}/Rating", Uuid::nil());
    let denied = json!({
        "type":"https://tools.ietf.org/html/rfc9110#section-15.5.5",
        "title":"Not Found","status":404
    });
    let bad = |field: &str| {
        json!({
            "type":"https://tools.ietf.org/html/rfc9110#section-15.5.1",
            "title":"One or more validation errors occurred.","status":400,
            "errors":{(field):["The value 'wrong' is not valid."]}
        })
    };
    for method in ["POST", "DELETE"] {
        request(&f.app, None, method, &path, None, StatusCode::UNAUTHORIZED).await;
        let spoof = format!("{path}?userId={}&likes=true", f.b.session.user_id);
        request(
            &f.app,
            Some(&f.a),
            method,
            &spoof,
            None,
            StatusCode::FORBIDDEN,
        )
        .await;
        let invalid = send(&f.app, Some(&f.a), method, "/UserItems/wrong/Rating", None).await;
        assert_problem(invalid, StatusCode::BAD_REQUEST, bad("itemId")).await;
        let unknown = send(&f.app, Some(&f.a), method, &missing, None).await;
        assert_problem(unknown, StatusCode::NOT_FOUND, denied.clone()).await;
    }
    let liked = f.call(&f.a, "POST", &format!("{path}?likes=true")).await;
    let invalid = send(
        &f.app,
        Some(&f.a),
        "POST",
        &format!("{path}?likes=wrong"),
        None,
    )
    .await;
    assert_problem(invalid, StatusCode::BAD_REQUEST, bad("likes")).await;
    accounts::set_grant(
        &pool,
        f.b.session.user_id,
        f.a.session.user_id,
        f.library,
        false,
    )
    .await
    .unwrap();
    for method in ["POST", "DELETE"] {
        let revoked = send(
            &f.app,
            Some(&f.a),
            method,
            &format!("{path}?likes=false"),
            None,
        )
        .await;
        assert_problem(revoked, StatusCode::NOT_FOUND, denied.clone()).await;
    }
    accounts::set_grant(
        &pool,
        f.b.session.user_id,
        f.a.session.user_id,
        f.library,
        true,
    )
    .await
    .unwrap();
    let data = format!("/UserItems/{}/UserData", f.item);
    assert_eq!(f.call(&f.a, "GET", &data).await, liked);
    assert!(f.call(&f.b, "GET", &data).await.get("Rating").is_none());
}
