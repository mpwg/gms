// SPDX-License-Identifier: AGPL-3.0-or-later

//! #55 T3 and #102. Jellyfin 12.4.0 PostUserImage, DeleteUserImage,
//! GetUserImage and HeadUserImage. Seerr 3.5.2 checks the public ETag.
//! https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json
//! The reference accepted standard Base64 and returned the original PNG.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use base64ct::{Base64, Encoding};
use gms_store::{
    accounts,
    api_keys::{self, MasterKey},
    posters::{Format, MAX_BYTES},
    sessions::{self, Device, Login},
    user_images::{self, Error},
};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

#[path = "support/images.rs"]
mod images;

const IMAGE: &str = "/UserImage";

fn path(user: Uuid) -> String {
    format!("{IMAGE}?userId={}", user.simple())
}

fn upload(path: &str, mime: &str, data: impl Into<Body>) -> Request<Body> {
    Request::post(path)
        .header(header::CONTENT_TYPE, mime)
        .body(data.into())
        .unwrap()
}

fn empty(method: Method, path: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .unwrap()
}

async fn send(
    app: &Router,
    token: Option<&str>,
    mut request: Request<Body>,
    status: StatusCode,
    expected: &[u8],
) -> HeaderMap {
    if let Some(token) = token {
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{token}""#).parse().unwrap(),
        );
    }
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), status);
    let (parts, body) = response.into_parts();
    assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
    let data = to_bytes(body, expected.len()).await.unwrap();
    assert_eq!(data.as_ref(), expected);
    parts.headers
}

async fn login(pool: &PgPool, name: &str) -> Login {
    sessions::authenticate(
        pool,
        name,
        "fixture".into(),
        Device {
            id: name,
            name: "Screen",
        },
    )
    .await
    .unwrap()
}

async fn setup(pool: &PgPool) -> (Router, Login, Login) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let actor = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    accounts::create_user(pool, actor, "Alex", "fixture".into())
        .await
        .unwrap();
    (app, login(pool, "Robin").await, login(pool, "Alex").await)
}

async fn save(app: &Router, login: &Login, target: &str, mime: &str, image: &[u8]) {
    let post = upload(target, mime, Base64::encode_string(image));
    send(app, Some(&login.token), post, StatusCode::NO_CONTENT, &[]).await;
}

async fn delete(app: &Router, login: &Login, target: &str) {
    let request = empty(Method::DELETE, target);
    send(
        app,
        Some(&login.token),
        request,
        StatusCode::NO_CONTENT,
        &[],
    )
    .await;
}

async fn published(app: &Router, path: &str, mime: &str, image: &[u8]) -> String {
    let head = send(app, None, empty(Method::HEAD, path), StatusCode::OK, &[]).await;
    let get = send(app, None, empty(Method::GET, path), StatusCode::OK, image).await;
    let etag = head[header::ETAG].to_str().unwrap();
    assert!(etag.len() > 2 && etag.starts_with('"') && etag.ends_with('"'));
    for headers in [&head, &get] {
        assert_eq!(headers[header::ETAG], etag);
        assert_eq!(headers[header::CONTENT_TYPE], mime);
        assert_eq!(headers[header::CONTENT_LENGTH], image.len().to_string());
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }
    etag.to_owned()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn seerr_can_check_the_original_image_until_the_owner_deletes_it(pool: PgPool) {
    let (app, _, user) = setup(&pool).await;
    let target = path(user.session.user_id);
    let image = images::png();
    save(&app, &user, &target, "image/png", &image).await;
    let tag = published(&app, &target, "image/png", &image).await;
    let head = user_images::get(&pool, user.session.user_id, false)
        .await
        .unwrap()
        .unwrap();
    assert!(head.data.is_none());
    assert_eq!(head.length as usize, image.len());
    let tagged = format!("{target}&tag=stale&format=Png");
    assert_eq!(published(&app, &tagged, "image/png", &image).await, tag);
    delete(&app, &user, &target).await;
    for method in [Method::GET, Method::HEAD] {
        send(
            &app,
            None,
            empty(method, &target),
            StatusCode::NOT_FOUND,
            &[],
        )
        .await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn admin_edits_only_the_selected_image_and_tags_identify_content_versions(pool: PgPool) {
    let (app, admin, user) = setup(&pool).await;
    let target = path(user.session.user_id);
    let admin_target = path(admin.session.user_id);
    let png = images::png();
    let jpeg = images::jpeg();
    save(&app, &user, IMAGE, "image/png", &png).await;
    let tag = published(&app, &target, "image/png", &png).await;
    save(&app, &admin, &target, "image/png", &png).await;
    assert_eq!(published(&app, &target, "image/png", &png).await, tag);
    save(&app, &admin, &target, "image/jpeg", &jpeg).await;
    let changed = published(&app, &target, "image/jpeg", &jpeg).await;
    assert_ne!(changed, tag);
    send(
        &app,
        None,
        empty(Method::GET, &admin_target),
        StatusCode::NOT_FOUND,
        &[],
    )
    .await;
    delete(&app, &admin, &target).await;
    send(
        &app,
        None,
        empty(Method::GET, &target),
        StatusCode::NOT_FOUND,
        &[],
    )
    .await;
    save(&app, &user, IMAGE, "image/jpeg", &jpeg).await;
    assert_ne!(published(&app, &target, "image/jpeg", &jpeg).await, changed);
    delete(&app, &user, IMAGE).await;
    send(
        &app,
        None,
        empty(Method::HEAD, &target),
        StatusCode::NOT_FOUND,
        &[],
    )
    .await;
}

async fn forbidden_changes(app: &Router, token: Option<&str>, target: &str, status: StatusCode) {
    let post = upload(
        target,
        "image/png",
        Base64::encode_string(&images::gray(42)),
    );
    for request in [post, empty(Method::DELETE, target)] {
        send(app, token, request, status, &[]).await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn writes_require_an_active_session_for_the_owner_or_an_admin(pool: PgPool) {
    let (app, admin, user) = setup(&pool).await;
    let master = std::sync::Arc::new(MasterKey::new([62; 32]));
    let target = path(admin.session.user_id);
    api_keys::create(&pool, admin.session.user_id, &master, "Fixture")
        .await
        .unwrap();
    let keys = api_keys::list(&pool, admin.session.user_id, &master)
        .await
        .unwrap();
    let app = app.layer(axum::Extension(master));
    let image = images::png();
    save(&app, &admin, &target, "image/png", &image).await;
    let tag = published(&app, &target, "image/png", &image).await;
    forbidden_changes(&app, None, &target, StatusCode::UNAUTHORIZED).await;
    forbidden_changes(
        &app,
        Some(&keys[0].token),
        &target,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    forbidden_changes(&app, Some(&user.token), &target, StatusCode::FORBIDDEN).await;
    sessions::logout(&pool, &admin.token, None).await.unwrap();
    forbidden_changes(&app, Some(&admin.token), &target, StatusCode::UNAUTHORIZED).await;
    assert_eq!(published(&app, &target, "image/png", &image).await, tag);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn permissions_are_rechecked_after_uploading_with_an_earlier_session(pool: PgPool) {
    let (app, admin, user) = setup(&pool).await;
    let id = user.session.user_id;
    let image = images::png();
    save(&app, &user, IMAGE, "image/png", &image).await;

    // The session snapshots still describe an owner and an administrator.
    sessions::logout(&pool, &user.token, None).await.unwrap();
    sqlx::query("UPDATE users SET role='user' WHERE id=$1")
        .bind(admin.session.user_id)
        .execute(&pool)
        .await
        .unwrap();
    let stale = user_images::save(&pool, &user.session, id, Format::Png, &images::gray(63)).await;
    assert!(matches!(stale, Err(Error::Unauthorized)));
    let demoted = user_images::delete(&pool, &admin.session, id).await;
    assert!(matches!(demoted, Err(Error::Forbidden)));
    published(&app, &path(id), "image/png", &image).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn public_reads_need_an_exact_id_and_never_expose_disabled_accounts(pool: PgPool) {
    let (app, admin, user) = setup(&pool).await;
    let target = path(user.session.user_id);
    let missing = path(Uuid::nil());
    let admin_target = path(admin.session.user_id);
    let auth = Some(user.token.as_str());
    save(&app, &user, &target, "image/png", &images::png()).await;
    send(
        &app,
        auth,
        empty(Method::GET, IMAGE),
        StatusCode::BAD_REQUEST,
        &[],
    )
    .await;
    let duplicate = format!("{target}&userId={}", admin.session.user_id);
    for invalid in ["/UserImage?userId=", "/UserImage?userId=bad", &duplicate] {
        forbidden_changes(&app, auth, invalid, StatusCode::BAD_REQUEST).await;
    }
    for method in [Method::GET, Method::HEAD] {
        for invalid in [
            IMAGE,
            "/UserImage?userId=bad",
            &duplicate,
            &format!("{target}&format=Jpg"),
        ] {
            send(
                &app,
                None,
                empty(method.clone(), invalid),
                StatusCode::BAD_REQUEST,
                &[],
            )
            .await;
        }
    }
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(user.session.user_id)
        .execute(&pool)
        .await
        .unwrap();
    forbidden_changes(&app, auth, &target, StatusCode::UNAUTHORIZED).await;
    forbidden_changes(&app, Some(&admin.token), &target, StatusCode::NOT_FOUND).await;
    for method in [Method::GET, Method::HEAD] {
        let absent = send(
            &app,
            None,
            empty(method.clone(), &missing),
            StatusCode::NOT_FOUND,
            &[],
        )
        .await;
        assert!(!absent.contains_key(header::ETAG));
        for path in [&target, &admin_target] {
            let response = send(
                &app,
                None,
                empty(method.clone(), path),
                StatusCode::NOT_FOUND,
                &[],
            )
            .await;
            assert_eq!(response, absent);
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_posts_do_not_replace_the_previous_version(pool: PgPool) {
    let (app, _, user) = setup(&pool).await;
    let target = path(user.session.user_id);
    let auth = Some(user.token.as_str());
    let image = images::png();
    let encoded = Base64::encode_string(&image);
    save(&app, &user, &target, "image/png", &image).await;
    let tag = published(&app, &target, "image/png", &image).await;
    for data in [
        image.clone(),
        vec![],
        b"not valid".to_vec(),
        Base64::encode_string(&image[..20]).into_bytes(),
        Base64::encode_string(b"<svg/>").into_bytes(),
    ] {
        send(
            &app,
            auth,
            upload(&target, "image/png", data),
            StatusCode::BAD_REQUEST,
            &[],
        )
        .await;
    }
    let mut duplicate = upload(&target, "image/png", encoded.clone());
    duplicate
        .headers_mut()
        .append(header::CONTENT_TYPE, "image/png".parse().unwrap());
    for req in [
        duplicate,
        upload(&target, "image/jpeg", encoded.clone()),
        upload(&target, "image/svg+xml", encoded),
    ] {
        send(&app, auth, req, StatusCode::UNSUPPORTED_MEDIA_TYPE, &[]).await;
    }
    let limit = MAX_BYTES.div_ceil(3) * 4;
    for size in [limit, limit + 1] {
        send(
            &app,
            auth,
            upload(&target, "image/png", vec![b'A'; size]),
            StatusCode::PAYLOAD_TOO_LARGE,
            &[],
        )
        .await;
    }
    assert_eq!(published(&app, &target, "image/png", &image).await, tag);
}
