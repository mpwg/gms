// SPDX-License-Identifier: AGPL-3.0-or-later

//! #90, #6. Unmodified Plezy 2.26.0 (Linux arm64) fetched item images
//! after login using only api_key on GMS 0397eda. GMS must serve those
//! GETs and equivalent HEADs under the current session and library grants.

use axum::http::request::Builder;
use tower::ServiceExt;

use super::{
    Body, Catalog, PgPool, Request, StatusCode, accounts, gray, header, request, sessions, to_bytes,
};

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_image_urls_follow_live_grants_and_session_revocation(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    c.refresh(&pool, 11, 22).await;
    let item = format!("/Items/{}", c.movie.simple());
    let detail = c.json(&item).await;
    let token = &c.login.token;
    let images = [
        ("Primary", &detail["ImageTags"]["Primary"], 11),
        ("Backdrop/0", &detail["BackdropImageTags"][0], 22),
    ];
    let urls = images.map(|(kind, tag, pixel)| {
        let tag = tag.as_str().unwrap();
        let url =
            format!("{item}/Images/{kind}?tag={tag}&api_key={token}&maxWidth=440&maxHeight=240");
        (url, pixel)
    });
    for (url, pixel) in &urls {
        let (headers, bytes) = request(&c.app, None, "GET", url, StatusCode::OK).await;
        assert_eq!(bytes, gray(*pixel));
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
        let (head, _) = request(&c.app, None, "HEAD", url, StatusCode::OK).await;
        assert_eq!(head, headers);
    }

    accounts::set_grant(&pool, c.admin, c.reader, c.library, false)
        .await
        .unwrap();
    for (url, _) in &urls {
        for method in ["GET", "HEAD"] {
            request(&c.app, None, method, url, StatusCode::NOT_FOUND).await;
        }
    }
    accounts::set_grant(&pool, c.admin, c.reader, c.library, true)
        .await
        .unwrap();
    sessions::logout(&pool, token, None).await.unwrap();
    for (url, _) in &urls {
        for method in ["GET", "HEAD"] {
            let (_, body) = request(&c.app, None, method, url, StatusCode::UNAUTHORIZED).await;
            assert!(body.is_empty());
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn query_credentials_cannot_list_or_edit_images_even_for_an_admin(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    c.refresh(&pool, 11, 22).await;
    let item = format!("/Items/{}", c.movie);
    let token = c.admin_token(&pool).await;
    for (method, suffix) in [
        ("GET", ""),
        ("GET", "/Images"),
        ("HEAD", "/Images"),
        ("POST", "/Images/Primary"),
        ("DELETE", "/Images/Backdrop/0"),
    ] {
        let url = format!("{item}{suffix}?api_key={token}");
        let (_, body) = request(&c.app, None, method, &url, StatusCode::UNAUTHORIZED).await;
        assert!(body.is_empty());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ambiguous_query_keys_cannot_fall_back_to_a_valid_header(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    c.refresh(&pool, 11, 22).await;
    let image = format!("/Items/{}/Images/Primary", c.movie);
    let token = &c.login.token;
    let other = c.admin_token(&pool).await;
    for query in [
        "api_key".to_owned(),
        "api_key=".to_owned(),
        "api_key=%zz".to_owned(),
        format!("api_key={other}"),
        format!("API_Key={token}"),
        format!("ApiKey={token}"),
        format!("api_key={token}&ApiKey={other}"),
        format!("api_key={token}&api_key={token}"),
        format!("api_key={token}&Api_Key={other}"),
        format!("%61pi_key={token}&api_key={token}"),
    ] {
        let (_, body) = c
            .read("GET", &format!("{image}?{query}"), StatusCode::UNAUTHORIZED)
            .await;
        assert!(body.is_empty());
    }
}

async fn get(c: &Catalog, builder: Builder, expected: StatusCode) {
    let response = c
        .app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected);
    let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
    if expected == StatusCode::UNAUTHORIZED {
        assert!(bytes.is_empty());
    } else {
        assert_eq!(bytes, gray(11));
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn image_credentials_must_agree_on_session_and_device(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    c.refresh(&pool, 11, 22).await;
    let image = format!("/Items/{}/Images/Primary", c.movie);
    let token = &c.login.token;
    let other = c.admin_token(&pool).await;
    let url = format!("{image}?api_key={token}");
    get(
        &c,
        Request::get(format!("{image}?ApiKey={token}")),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let auth = format!(r#"MediaBrowser DeviceId="reader", Token="{token}""#);
    let matched = Request::get(&url)
        .header(header::AUTHORIZATION, &auth)
        .header("X-Emby-Token", token)
        .header("X-MediaBrowser-Token", token);
    get(&c, matched, StatusCode::OK).await;
    let metadata =
        Request::get(&url).header(header::AUTHORIZATION, r#"MediaBrowser DeviceId="reader""#);
    get(&c, metadata, StatusCode::OK).await;
    for invalid in [
        "Basic malformed",
        r#"MediaBrowser Token="""#,
        r#"MediaBrowser token="other""#,
        r#"MediaBrowser DeviceId="wrong""#,
        r#"MediaBrowser deviceid="wrong""#,
    ] {
        let req = Request::get(&url).header(header::AUTHORIZATION, invalid);
        get(&c, req, StatusCode::UNAUTHORIZED).await;
    }
    for name in ["X-Emby-Token", "X-MediaBrowser-Token"] {
        for req in [
            Request::get(&image).header(name, token),
            Request::get(&url).header(name, &other),
            Request::get(&url).header(name, token).header(name, token),
            Request::get(&image)
                .header(header::AUTHORIZATION, &auth)
                .header(name, &other),
        ] {
            get(&c, req, StatusCode::UNAUTHORIZED).await;
        }
    }
}
