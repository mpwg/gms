// SPDX-License-Identifier: AGPL-3.0-or-later

//! #89. Playlist mutations on Jellyfin 12.4.0 with three synthetic movies.

use super::{
    Body, Catalog, Item, PgPool, Request, ServiceExt, StatusCode, Uuid, Value, accounts, header,
    playable, to_bytes, token,
};
use serde_json::json;

async fn write(
    c: &Catalog,
    token: Option<&str>,
    method: &str,
    path: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> Value {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{token}""#),
        );
    }
    let body = if let Some(value) = body {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(value.to_string())
    } else {
        Body::empty()
    };
    let response = c
        .app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "{method} {path}");
    if matches!(expected, StatusCode::OK | StatusCode::BAD_REQUEST) {
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
    }
    let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
    if matches!(
        expected,
        StatusCode::NO_CONTENT | StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
    ) {
        assert!(bytes.is_empty());
    }
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

async fn films(pool: &PgPool, c: &Catalog) -> (Uuid, [String; 3]) {
    let films = c.library(pool, "movies", "Films", true).await;
    let mut ids = Vec::new();
    for title in ["Indigo", "Azure", "Gold"] {
        ids.push(
            playable(pool, films, Item::Movie, title)
                .await
                .simple()
                .to_string(),
        );
    }
    (films, ids.try_into().unwrap())
}

async fn create(c: &Catalog, owner: &str, data: Value) -> String {
    let result = write(
        c,
        Some(owner),
        "POST",
        "/Playlists",
        Some(data),
        StatusCode::OK,
    )
    .await;
    let id = result["Id"].as_str().unwrap();
    assert_eq!(Uuid::parse_str(id).unwrap().simple().to_string(), id);
    format!("/Playlists/{id}")
}

fn ids(page: &Value) -> Vec<&str> {
    page["Items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            assert_eq!(row["Id"], row["PlaylistItemId"]);
            row["Id"].as_str().unwrap()
        })
        .collect()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t1_move_insert_and_remove_keep_the_observed_entry_order(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let (_, [a, b, last]) = films(&pool, &c).await;
    let data = json!({"Name":"Practice","UserId":c.reader,"Ids":[a,b,last],"IsPublic":false,"MediaType":"Video"});
    let list = create(&c, &c.token, data).await;
    assert_eq!(
        c.read(&list).await,
        json!({"ItemIds":[a,b,last],"OpenAccess":false,"Shares":[]})
    );
    let items = format!("{list}/Items");
    let user = Some(c.token.as_str());
    write(
        &c,
        user,
        "POST",
        &format!("{items}/{last}/Move/0"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let page = c.read(&items).await;
    assert_eq!(page["TotalRecordCount"], 3);
    assert_eq!(ids(&page), [&last, &a, &b]);
    write(
        &c,
        user,
        "POST",
        &format!("{items}?ids={last}&position=1"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let duplicate = c.read(&items).await;
    assert_eq!(ids(&duplicate), [&last, &last, &a, &b]);
    for row in &duplicate["Items"].as_array().unwrap()[..2] {
        assert_eq!(row["UserData"]["ItemId"], last);
    }
    for _ in 0..2 {
        write(
            &c,
            user,
            "DELETE",
            &format!("{items}?entryIds={last}"),
            None,
            StatusCode::NO_CONTENT,
        )
        .await;
        assert_eq!(ids(&c.read(&items).await), [&a, &b]);
    }
    let page = c
        .read(&format!(
            "{items}?startIndex=1&limit=1&enableUserData=false"
        ))
        .await;
    assert_eq!(page["StartIndex"], 1);
    assert_eq!(page["TotalRecordCount"], 2);
    assert_eq!(ids(&page), [&b]);
    assert!(page["Items"][0].get("UserData").is_none());
    write(
        &c,
        user,
        "POST",
        &list,
        Some(json!({"Name":"Changed","Ids":null,"IsPublic":true})),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(
        c.read(&list).await,
        json!({"ItemIds":[a,b],"OpenAccess":true,"Shares":[]})
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t2_share_never_substitutes_for_the_library_grant_or_item_edit_right(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let (library, [a, b, last]) = films(&pool, &c).await;
    let owner = token(&pool, "Robin").await;
    let share = json!({"UserId":c.reader.simple().to_string(),"CanEdit":false});
    let list = create(
        &c,
        &owner,
        json!({"Name":"Shared viewing","Ids":[a,b,last],"Users":[share],"IsPublic":false}),
    )
    .await;
    let items = format!("{list}/Items");
    let remove = format!("{items}?entryIds={a}");
    gms_store::user_data::update(
        &pool,
        c.reader,
        Uuid::parse_str(&a).unwrap(),
        gms_store::user_data::Update {
            is_favorite: Some(true),
            played: Some(true),
        },
    )
    .await
    .unwrap()
    .unwrap();
    let marked = c.read(&items).await;
    assert_eq!(marked["Items"][0]["UserData"]["IsFavorite"], true);
    assert_eq!(marked["Items"][0]["UserData"]["Played"], true);
    assert_eq!(ids(&c.read(&items).await), [&a, &b, &last]);
    write(
        &c,
        Some(&c.token),
        "DELETE",
        &remove,
        None,
        StatusCode::FORBIDDEN,
    )
    .await;
    let read = async |path: String| super::get(&c.app, &path, Some(&owner), StatusCode::OK).await;
    assert_eq!(ids(&read(items.clone()).await), [&a, &b, &last]);
    let own = read(items.clone()).await;
    assert_eq!(own["Items"][0]["UserData"]["IsFavorite"], false);
    assert_eq!(own["Items"][0]["UserData"]["Played"], false);

    let users = format!("{list}/Users");
    let user = format!("{users}/{}", c.reader.simple());
    assert_eq!(read(users.clone()).await, json!([share]));
    assert_eq!(read(user.clone()).await, share);
    assert_eq!(read(format!("{users}/{}", c.admin)).await["CanEdit"], true);
    write(
        &c,
        Some(&owner),
        "POST",
        &user,
        Some(json!({"CanEdit":null})),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(read(user.clone()).await, share);
    write(
        &c,
        Some(&owner),
        "POST",
        &user,
        Some(json!({"CanEdit":true})),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(read(user.clone()).await["CanEdit"], true);
    write(
        &c,
        Some(&c.token),
        "DELETE",
        &remove,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(ids(&read(items.clone()).await), [&b, &last]);
    accounts::set_grant(&pool, c.admin, c.reader, library, false)
        .await
        .unwrap();
    assert_eq!(c.read(&items).await["Items"], json!([]));
    assert_eq!(c.read(&list).await["ItemIds"], json!([]));
    write(
        &c,
        Some(&owner),
        "DELETE",
        &user,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(read(users).await, json!([]));
    assert_eq!(ids(&read(items).await), [&b, &last]);
    assert_eq!(
        super::send(&c.app, &list, Some(&c.token)).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn legacy_create_and_invalid_requests_use_the_authenticated_account(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let (_, [a, b, _]) = films(&pool, &c).await;
    let result = write(
        &c,
        Some(&c.token),
        "POST",
        &format!(
            "/Playlists?name=Queue&ids={a},{b}&userId={}&mediaType=Video",
            c.reader
        ),
        None,
        StatusCode::OK,
    )
    .await;
    let list = format!("/Playlists/{}", result["Id"].as_str().unwrap());
    assert_eq!(c.read(&list).await["ItemIds"], json!([a, b]));
    let error = write(
        &c,
        Some(&c.token),
        "POST",
        &format!("{list}/Items/{b}/Move/wrong"),
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        error["errors"]["newIndex"],
        json!(["The value 'wrong' is not valid."])
    );
    c.validation_error(
        "/Playlists/wrong/Items",
        "playlistId",
        "The value 'wrong' is not valid.",
    )
    .await;
    write(
        &c,
        None,
        "POST",
        "/Playlists",
        Some(json!({"Name":"Denied"})),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    write(
        &c,
        Some(&c.token),
        "POST",
        "/Playlists",
        Some(json!({"Name":"Denied","UserId":c.admin})),
        StatusCode::FORBIDDEN,
    )
    .await;
    for path in [
        list.clone(),
        format!("{list}/Items"),
        format!("{list}/Users"),
        format!("{list}/Users/{}", c.admin),
    ] {
        assert_eq!(
            super::send(&c.app, &path, None).await.status(),
            StatusCode::UNAUTHORIZED
        );
        if !path.ends_with("/Users") {
            write(&c, None, "POST", &path, None, StatusCode::UNAUTHORIZED).await;
            if path != list {
                write(&c, None, "DELETE", &path, None, StatusCode::UNAUTHORIZED).await;
            }
        }
    }
    write(
        &c,
        None,
        "POST",
        &format!("{list}/Items/{b}/Move/0"),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    assert_eq!(c.read(&list).await["ItemIds"], json!([a, b]));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn playlist_validation_distinguishes_missing_properties_from_unknown_lists(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let user = Some(c.token.as_str());
    let error = write(
        &c,
        user,
        "POST",
        "/Playlists",
        Some(json!({"Ids":[]})),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        error["errors"]["$"],
        json!([
            "JSON deserialization for type 'Jellyfin.Api.Models.PlaylistDtos.CreatePlaylistDto' was missing required properties including: 'Name'."
        ])
    );
    for path in [
        "/Playlists/wrong",
        "/Playlists/wrong/Users",
        "/Playlists/wrong/Users/01010101010141018101010101010101",
    ] {
        c.validation_error(path, "playlistId", "The value 'wrong' is not valid.")
            .await;
    }
    for (method, path, data) in [
        ("POST", "/Playlists/wrong", Some(json!({"Name":"Other"}))),
        ("POST", "/Playlists/wrong/Items", None),
        ("DELETE", "/Playlists/wrong/Items", None),
        (
            "POST",
            "/Playlists/wrong/Users/01010101010141018101010101010101",
            Some(json!({"CanEdit":false})),
        ),
        (
            "DELETE",
            "/Playlists/wrong/Users/01010101010141018101010101010101",
            None,
        ),
    ] {
        let error = write(&c, user, method, path, data, StatusCode::BAD_REQUEST).await;
        assert_eq!(
            error["errors"]["playlistId"],
            json!(["The value 'wrong' is not valid."])
        );
    }
    let missing = super::send(
        &c.app,
        "/Playlists/01010101010141018101010101010101/Items",
        user,
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        to_bytes(missing.into_body(), 1024).await.unwrap(),
        r#""Playlist not found""#
    );
}
