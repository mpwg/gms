// SPDX-License-Identifier: AGPL-3.0-or-later

//! #89 T3. Jellyfin 12.4.0 accepted repeated adds and returned a BoxSet
//! through GetItemCollections for the remaining synthetic movie.

use super::{
    Body, Catalog, Item, PgPool, Request, ServiceExt, StatusCode, Uuid, Value, accounts, get,
    header, playable, to_bytes, token,
};
use axum::http::Method;
use serde_json::json;

async fn write(
    c: &Catalog,
    method: Method,
    path: &str,
    auth: Option<&str>,
    expected: StatusCode,
) -> Value {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(auth) = auth {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{auth}""#),
        );
    }
    let response = c
        .app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "{path}");
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 4096).await.unwrap();
    match expected {
        StatusCode::OK => {
            assert_eq!(
                parts.headers[header::CONTENT_TYPE],
                "application/json; charset=utf-8"
            );
            serde_json::from_slice(&bytes).unwrap()
        }
        StatusCode::BAD_REQUEST if !bytes.is_empty() => {
            if parts.headers[header::CONTENT_TYPE] == "application/json; charset=utf-8" {
                return serde_json::from_slice(&bytes).unwrap();
            }
            assert_eq!(parts.headers[header::CONTENT_TYPE], "text/plain");
            json!(std::str::from_utf8(&bytes).unwrap())
        }
        _ => {
            assert!(bytes.is_empty());
            Value::Null
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn repeated_add_then_remove_keeps_only_the_second_movie_in_the_collection(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let admin = token(&pool, "Robin").await;
    let library = c.library(&pool, "movies", "Cinema", true).await;
    let a = playable(&pool, library, Item::Movie, "Azure").await;
    let b = playable(&pool, library, Item::Movie, "Gold").await;
    let create = format!(
        "/Collections?name=Practice%20films&ids={}&isLocked=false",
        a.simple()
    );
    let created = write(&c, Method::POST, &create, Some(&admin), StatusCode::OK).await;
    let id = Uuid::parse_str(created["Id"].as_str().unwrap())
        .unwrap()
        .simple()
        .to_string();
    assert_eq!(created, json!({"Id":id}));
    let first = format!("/Items/{a}/Collections");
    let second = format!("/Items/{b}/Collections");
    assert_eq!(c.read(&first).await["Items"][0]["Id"], id);
    let add = format!("/Collections/{id}/Items?ids={b}");
    for _ in 0..2 {
        write(&c, Method::POST, &add, Some(&admin), StatusCode::NO_CONTENT).await;
    }
    let remove = format!("/Collections/{id}/Items?ids={a}");
    write(
        &c,
        Method::DELETE,
        &remove,
        Some(&admin),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(
        c.read(&first).await,
        json!({"Items":[], "StartIndex":0, "TotalRecordCount":0})
    );

    let page = c.read(&second).await;
    assert_eq!(page["TotalRecordCount"], 1);
    assert_eq!(page["Items"].as_array().unwrap().len(), 1);
    let row = &page["Items"][0];
    assert_eq!(row["Id"], id);
    assert_eq!(row["Name"], "Practice films");
    assert_eq!(row["ServerId"], c.read("/Items/Root").await["Id"]);
    assert_eq!(row["Type"], "BoxSet");
    assert_eq!(row["IsFolder"], true);
    assert_eq!(row["MediaType"], "Unknown");
    assert_eq!(row["DisplayOrder"], "PremiereDate");
    assert!(row.get("LockData").is_none());
    assert_eq!(c.read(&format!("{second}?fields=LockData")).await, page);
    assert_eq!(
        c.read(&format!("{second}?limit=0")).await["Items"],
        json!([])
    );
    assert_eq!(
        c.read(&format!("{second}?startIndex=1&limit=1")).await,
        json!({"Items":[], "StartIndex":1, "TotalRecordCount":1})
    );
    accounts::set_grant(&pool, c.admin, c.reader, library, false)
        .await
        .unwrap();
    get(&c.app, &second, Some(&c.token), StatusCode::NOT_FOUND).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn malformed_removal_preserves_every_membership(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let admin = token(&pool, "Robin").await;
    let library = c.library(&pool, "movies", "Cinema", true).await;
    let a = playable(&pool, library, Item::Movie, "Azure").await;
    let b = playable(&pool, library, Item::Movie, "Gold").await;
    let create = format!("/Collections?name=Pair&ids={a}");
    let created = write(&c, Method::POST, &create, Some(&admin), StatusCode::OK).await;
    let id = created["Id"].as_str().unwrap();
    let add = format!("/Collections/{id}/Items?ids={b},wrong");
    write(&c, Method::POST, &add, Some(&admin), StatusCode::NO_CONTENT).await;
    let remove = format!("/Collections/{id}/Items?ids={a},wrong");
    write(
        &c,
        Method::DELETE,
        &remove,
        Some(&admin),
        StatusCode::BAD_REQUEST,
    )
    .await;
    for item in [a, b] {
        let page = c.read(&format!("/Items/{item}/Collections")).await;
        assert_eq!(page["TotalRecordCount"], 1);
        assert_eq!(page["Items"][0]["Id"], id);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn collection_writes_require_an_admin_and_invalid_adds_never_create_membership(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let admin = token(&pool, "Robin").await;
    let films = c.library(&pool, "movies", "Cinema", true).await;
    let movie = playable(&pool, films, Item::Movie, "Azure").await;
    let memberships = format!("/Items/{movie}/Collections");
    get(&c.app, &memberships, None, StatusCode::UNAUTHORIZED).await;
    c.validation_error(
        "/Items/wrong/Collections",
        "itemId",
        "The value 'wrong' is not valid.",
    )
    .await;
    get(
        &c.app,
        &format!("/Items/{}/Collections", Uuid::nil()),
        Some(&c.token),
        StatusCode::NOT_FOUND,
    )
    .await;

    let create = "/Collections?name=Empty";
    for method in [Method::POST, Method::DELETE] {
        let problem = write(
            &c,
            method,
            "/Collections/wrong/Items",
            Some(&admin),
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(
            problem["errors"]["collectionId"],
            json!(["The value 'wrong' is not valid."])
        );
    }
    let created = write(&c, Method::POST, create, Some(&admin), StatusCode::OK).await;
    let items = format!("/Collections/{}/Items", created["Id"].as_str().unwrap());
    let change = format!("{items}?ids={movie}");
    for (method, path) in [
        (Method::POST, create),
        (Method::POST, &change),
        (Method::DELETE, &change),
    ] {
        write(&c, method.clone(), path, None, StatusCode::UNAUTHORIZED).await;
        write(&c, method, path, Some(&c.token), StatusCode::FORBIDDEN).await;
    }

    for path in [&items, &format!("{items}?ids=wrong")] {
        write(&c, Method::POST, path, Some(&admin), StatusCode::NO_CONTENT).await;
    }
    for missing in [
        format!("{items}?ids={movie},{}", Uuid::nil()),
        format!("{items}?ids={movie}&ids={}", Uuid::nil()),
        format!("/Collections/{}/Items?ids={movie}", Uuid::nil()),
    ] {
        let body = write(
            &c,
            Method::POST,
            &missing,
            Some(&admin),
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(body, "Error processing request.");
    }
    for path in [
        "/Collections?name=One&ids=wrong",
        &format!("/Collections?name=Nested&parentId={films}"),
    ] {
        write(
            &c,
            Method::POST,
            path,
            Some(&admin),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    assert_eq!(c.read(&memberships).await["TotalRecordCount"], 0);
}
