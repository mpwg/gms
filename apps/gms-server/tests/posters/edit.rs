// SPDX-License-Identifier: AGPL-3.0-or-later

//! #90 T1. Unmodified Jellyfin 12.4.0 accepts Base64 text in PNG/JPEG
//! uploads and replies 204 to both POST and repeated DELETE. GMS retains
//! provider images and restricts changes to current administrators.
//! Jellyfin 12.4.0 overwrote the only poster on POST with ?imageIndex=1.
//! GMS rejects nonzero indices on writes to protect the existing selection.

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use base64ct::{Base64, Encoding};
use gms_store::{
    artwork::{self, Kind::Primary},
    catalog::{self, Item},
    sessions,
};
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use super::{Catalog, gray, jpeg, png, request};

async fn post(
    c: &Catalog,
    token: &str,
    path: &str,
    mime: &str,
    body: impl Into<Body>,
    expected: StatusCode,
) -> Vec<u8> {
    let upload = Request::post(path)
        .header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{token}""#),
        )
        .header(header::CONTENT_TYPE, mime)
        .body(body.into())
        .unwrap();
    let response = c.app.clone().oneshot(upload).await.unwrap();
    assert_eq!(response.status(), expected, "POST {path} {mime}");
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    if expected == StatusCode::NO_CONTENT {
        assert!(body.is_empty());
    }
    body.to_vec()
}

async fn second_movie(c: &Catalog, pool: &PgPool) -> Uuid {
    let mut db = pool.acquire().await.unwrap();
    let root = sqlx::query_scalar("SELECT root_id FROM media_files WHERE id=$1")
        .bind(c.file)
        .fetch_one(&mut *db)
        .await
        .unwrap();
    let movie = catalog::create_item(&mut db, c.library, Item::Movie, "Opal")
        .await
        .unwrap();
    let edition = catalog::edition(&mut db, movie, "Original").await.unwrap();
    let file = Uuid::new_v4();
    catalog::save_file(&mut db, c.library, root, file, "Opal.mp4")
        .await
        .unwrap();
    catalog::link_file(&mut db, edition, file).await.unwrap();
    movie
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t1_indexed_upload_changes_only_the_requested_movie_poster(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let token = c.admin_token(&pool).await;
    let other = second_movie(&c, &pool).await;
    c.refresh(&pool, 16, 32).await;
    artwork::select(&pool, c.admin, other, Primary, &gray(239))
        .await
        .unwrap();
    let path = format!("/Items/{}/Images/Primary", c.movie.simple());
    let second = format!("/Items/{other}/Images/Primary");
    for (uri, pixel) in [(&path, 16), (&second, 239)] {
        assert_eq!(c.read("GET", uri, StatusCode::OK).await.1, gray(pixel));
    }

    post(
        &c,
        &token,
        &format!("{path}/0"),
        "image/png",
        Base64::encode_string(&png()),
        StatusCode::NO_CONTENT,
    )
    .await;
    c.image("Primary", &png()).await;
    assert_eq!(c.read("GET", &second, StatusCode::OK).await.1, gray(239));
    c.image("Backdrop", &gray(32)).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn deleting_the_manual_image_twice_preserves_the_provider_image(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let token = c.admin_token(&pool).await;
    c.refresh(&pool, 16, 32).await;
    let path = format!("/Items/{}/Images/Backdrop", c.movie);
    post(
        &c,
        &token,
        &path,
        "image/jpeg",
        Base64::encode_string(&jpeg()),
        StatusCode::NO_CONTENT,
    )
    .await;
    let (headers, data) = c.read("GET", &path, StatusCode::OK).await;
    assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(data, jpeg());
    for uri in [&path, &format!("{path}/0")] {
        let (_, body) = request(&c.app, Some(&token), "DELETE", uri, StatusCode::NO_CONTENT).await;
        assert!(body.is_empty());
        c.image("Backdrop", &gray(32)).await;
    }
    c.image("Primary", &gray(16)).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn anonymous_read_only_and_revoked_sessions_cannot_edit_the_poster(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let path = format!("/Items/{}/Images/Primary", c.movie);
    for method in ["POST", "DELETE"] {
        request(
            &c.app,
            None,
            method,
            "/Items/wrong/Images/Primary",
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
    artwork::select(&pool, c.admin, c.movie, Primary, &gray(16))
        .await
        .unwrap();
    let token = c.admin_token(&pool).await;
    sessions::logout(&pool, &token, None).await.unwrap();
    for (token, expected) in [
        (&c.login.token, StatusCode::FORBIDDEN),
        (&token, StatusCode::UNAUTHORIZED),
    ] {
        post(
            &c,
            token,
            &path,
            "image/png",
            Base64::encode_string(&png()),
            expected,
        )
        .await;
        request(&c.app, Some(token), "DELETE", &path, expected).await;
        c.image("Primary", &gray(16)).await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn revocation_during_upload_prevents_publishing_the_replacement(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    c.refresh(&pool, 16, 32).await;
    let token = c.admin_token(&pool).await;
    let path = format!("/Items/{}/Images/Primary", c.movie);
    let revoked = token.clone();
    // The server polls the body only after authenticating the administrator.
    let body = Body::from_stream(futures_util::stream::once(async move {
        sessions::logout(&pool, &revoked, None).await.unwrap();
        Ok::<_, std::convert::Infallible>(Base64::encode_string(&png()))
    }));
    post(
        &c,
        &token,
        &path,
        "image/png",
        body,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    c.image("Primary", &gray(16)).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn changes_reject_invalid_targets_without_replacing_the_manual_image(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let token = c.admin_token(&pool).await;
    let path = format!("/Items/{}/Images/Primary", c.movie);
    artwork::select(&pool, c.admin, c.movie, Primary, &gray(16))
        .await
        .unwrap();
    for (uri, field) in [
        ("/Items/wrong/Images/Primary".to_owned(), Some("itemId")),
        (format!("{path}/wrong"), Some("imageIndex")),
        (format!("{path}/1"), None),
        (format!("{path}?imageIndex=1"), None),
        (format!("{path}?ImageIndex=wrong"), Some("imageIndex")),
        (format!("/Items/{}/Images/Primary", Uuid::new_v4()), None),
    ] {
        let expected = if field.is_some() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::NOT_FOUND
        };
        let posted = post(
            &c,
            &token,
            &uri,
            "image/png",
            Base64::encode_string(&png()),
            expected,
        )
        .await;
        let (_, deleted) = request(&c.app, Some(&token), "DELETE", &uri, expected).await;
        if let Some(field) = field {
            for body in [posted, deleted] {
                let problem: Value = serde_json::from_slice(&body).unwrap();
                assert!(problem["errors"][field].is_array(), "{uri}");
            }
        }
    }
    c.image("Primary", &gray(16)).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn bad_uploads_leave_the_last_manual_image_untouched(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let token = c.admin_token(&pool).await;
    let path = format!("/Items/{}/Images/Primary", c.movie);
    artwork::select(&pool, c.admin, c.movie, Primary, &gray(16))
        .await
        .unwrap();
    for (mime, data, expected) in [
        ("image/png", "%%%".to_owned(), StatusCode::BAD_REQUEST),
        (
            "image/png",
            Base64::encode_string(&png()[..33]),
            StatusCode::BAD_REQUEST,
        ),
        (
            "image/png",
            Base64::encode_string(&jpeg()),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            "image/gif",
            Base64::encode_string(&png()),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            "image/png",
            // A final unpadded quartet represents 8 MiB + 1 byte.
            "A".repeat(11_184_812),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        post(&c, &token, &path, mime, data, expected).await;
    }
    c.image("Primary", &gray(16)).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_deleted_poster_without_a_provider_disappears(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let token = c.admin_token(&pool).await;
    let path = format!("/Items/{}/Images/Primary", c.movie);
    post(
        &c,
        &token,
        &path,
        "image/png",
        Base64::encode_string(&png()),
        StatusCode::NO_CONTENT,
    )
    .await;
    c.image("Primary", &png()).await;
    request(
        &c.app,
        Some(&token),
        "DELETE",
        &format!("{path}/0"),
        StatusCode::NO_CONTENT,
    )
    .await;
    c.read("GET", &path, StatusCode::NOT_FOUND).await;
}
