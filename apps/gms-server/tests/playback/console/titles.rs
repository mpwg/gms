// SPDX-License-Identifier: AGPL-3.0-or-later

//! Browser acceptance for #82 using local provider fixtures.

use super::{
    Body, HOST, HeaderMap, LOGIN, Library, ORIGIN, PgPool, Request, Router, ServiceExt, StatusCode,
    get, header, send, sign_in, submit, to_bytes, web,
};
use gms_store::{
    artwork::{
        self,
        Kind::{Backdrop, Primary},
    },
    metadata::{self, Field, Translation},
};
use uuid::Uuid;

#[path = "../../support/images.rs"]
mod images;

fn path(movie: &Library) -> String {
    format!("/admin/libraries/{}/titles/{}", movie.library, movie.item)
}

async fn refresh(pool: &PgPool, movie: &Library, title: &str, description: &str, image: &[u8]) {
    let text = |field, value| Translation {
        language: "de",
        field,
        value,
    };
    metadata::ingest(
        pool,
        movie.admin,
        movie.item,
        metadata::Provider::Tmdb,
        &[
            text(Field::Title, title),
            text(Field::Overview, description),
        ],
    )
    .await
    .unwrap();
    artwork::ingest(
        pool,
        movie.admin,
        movie.item,
        Primary,
        artwork::Provider::Tmdb,
        "cover",
        image,
    )
    .await
    .unwrap();
}

async fn tag(pool: &PgPool, movie: &Library) -> Uuid {
    artwork::get(pool, movie.admin, movie.item, Primary, false)
        .await
        .unwrap()
        .unwrap()
        .tag
}

async fn preview(app: &Router, path: &str, cookie: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
    let req = Request::builder()
        .uri(path)
        .header(header::HOST, HOST)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let (parts, body) = app.clone().oneshot(req).await.unwrap().into_parts();
    (
        parts.status,
        parts.headers,
        to_bytes(body, 1024).await.unwrap().to_vec(),
    )
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn provider_refresh_keeps_the_locked_title_and_poster_until_released(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    refresh(&pool, &movie, "Bernstein", "Erste Fassung", &images::png()).await;
    artwork::ingest(
        &pool,
        movie.admin,
        movie.item,
        Backdrop,
        artwork::Provider::Tvdb,
        "landscape",
        &images::jpeg(),
    )
    .await
    .unwrap();
    let base = path(&movie);
    let url = format!("{base}?language=de");
    let image = format!("{base}/de/images/primary/{}", tag(&pool, &movie).await);
    let title = format!("{base}/de/text/title");
    let initial = get(&app, &url, &cookie).await;
    assert_eq!(initial.status, StatusCode::OK);
    assert!(initial.html.contains("Bernstein") && initial.html.contains("Erste Fassung"));
    assert!(initial.html.contains(&format!("src=\"{image}\"")));
    assert!(
        initial.headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("img-src 'self'")
    );
    let backdrop_tag = artwork::get(&pool, movie.admin, movie.item, Backdrop, false)
        .await
        .unwrap()
        .unwrap()
        .tag;
    let backdrop = format!("{base}/de/images/backdrop/{backdrop_tag}");
    assert!(initial.html.contains(&format!("src=\"{backdrop}\"")));
    assert_eq!(preview(&app, &backdrop, &cookie).await.2, images::jpeg());
    for (target, fields) in [(&title, "value=Mein+Film"), (&image, "")] {
        let action = format!("{target}/lock");
        let response = submit(&app, &cookie, &initial, &action, fields).await;
        assert_eq!(response.status, StatusCode::SEE_OTHER);
        assert_eq!(response.headers[header::LOCATION], url);
    }

    refresh(
        &pool,
        &movie,
        "Neuer Titel",
        "Neue Beschreibung",
        &images::jpeg(),
    )
    .await;
    let updated = get(&app, &url, &cookie).await;
    assert!(updated.html.contains("Mein Film") && updated.html.contains("Neue Beschreibung"));
    assert_eq!(updated.html.matches("Manual · Locked").count(), 2);
    assert!(updated.html.contains("TVDB · Automatic"));
    assert!(!updated.html.contains("Neuer Titel") && !updated.html.contains("Erste Fassung"));
    let (status, headers, bytes) = preview(&app, &image, &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(bytes, images::png());
    for target in [&title, &image] {
        let action = format!("{target}/unlock");
        assert_eq!(
            submit(&app, &cookie, &updated, &action, "").await.status,
            StatusCode::SEE_OTHER
        );
    }
    let released = get(&app, &url, &cookie).await;
    assert!(released.html.contains("Neuer Titel") && !released.html.contains("Mein Film"));
    let replacement = format!("{base}/de/images/primary/{}", tag(&pool, &movie).await);
    assert_ne!(replacement, image);
    assert!(released.html.contains(&format!("src=\"{replacement}\"")));
    assert_eq!(
        preview(&app, &image, &cookie).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, headers, bytes) = preview(&app, &replacement, &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(bytes, images::jpeg());
    // Neither an old lock action nor a late release may affect a new image.
    for (page, action) in [(&initial, "lock"), (&updated, "unlock")] {
        let reply = submit(&app, &cookie, page, &format!("{image}/{action}"), "").await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn proofs_bind_language_field_action_and_title_and_previews_require_the_admin_cookie(
    pool: PgPool,
) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    refresh(&pool, &movie, "Bernstein", "Beschreibung", &images::png()).await;
    let base = path(&movie);
    let url = format!("{base}?language=de");
    let image = format!("{base}/de/images/primary/{}", tag(&pool, &movie).await);
    let action = format!("{base}/de/text/title/lock");
    let page = get(&app, &url, &cookie).await;
    assert_eq!(page.status, StatusCode::OK);
    let user = format!("__Host-gms-admin={}", movie.login.token);
    for outsider in ["", &user] {
        let denied = get(&app, &url, outsider).await;
        assert_eq!(denied.status, StatusCode::SEE_OTHER);
        assert_eq!(denied.headers[header::LOCATION], LOGIN);
        assert!(!denied.html.contains("Bernstein"));
        let (status, _, bytes) = preview(&app, &image, outsider).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(bytes.is_empty());
        let rejected = submit(&app, outsider, &page, &action, "value=other").await;
        assert_eq!(rejected.status, StatusCode::FORBIDDEN);
    }
    let wrong = sqlx::query_scalar::<_, Uuid>(
        "INSERT INTO libraries(name,kind) VALUES('Other','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let foreign = |path: &str| path.replace(&movie.library.to_string(), &wrong.to_string());
    assert_eq!(
        get(&app, &foreign(&url), &cookie).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        preview(&app, &foreign(&image), &cookie).await.0,
        StatusCode::NOT_FOUND
    );
    // Use a signed request for a mismatched library to exercise the scope check itself.
    let bad_path = foreign(&action);
    let proof = gms_auth::form::proof(cookie.split_once('=').unwrap().1, ORIGIN, &bad_path);
    let denied = send(
        &app,
        &bad_path,
        &cookie,
        ORIGIN,
        Some(format!("proof={proof}&value=other")),
    )
    .await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);
    let proof = page.proof_for(&action);
    for target in [
        action.replace("/de/", "/en/"),
        action.replace("/title/", "/overview/"),
        action.replace("/lock", "/unlock"),
        action.replace(&movie.item.to_string(), &Uuid::new_v4().to_string()),
    ] {
        let denied = send(
            &app,
            &target,
            &cookie,
            ORIGIN,
            Some(format!("proof={proof}&value=other")),
        )
        .await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN);
    }
    assert!(get(&app, &url, &cookie).await.html.contains("Bernstein"));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn language_switch_keeps_corrections_separate_and_all_text_is_escaped(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    refresh(
        &pool,
        &movie,
        "A < B",
        "</textarea><script>alert()</script>",
        &images::png(),
    )
    .await;
    let base = path(&movie);
    let german = get(&app, &format!("{base}?language=de"), &cookie).await;
    assert!(german.html.contains("A &lt; B"));
    assert!(german.html.contains("&lt;/textarea&gt;&lt;script&gt;"));
    assert!(!german.html.contains("<script"));
    let url = format!("{base}?language=fr-ca");
    let page = get(&app, &url, &cookie).await;
    assert!(page.html.contains("name=\"language\"") && !page.html.contains("A &lt; B"));
    for field in ["title", "original-title", "tagline", "overview"] {
        let action = format!("{base}/fr-ca/text/{field}/lock");
        let response = submit(
            &app,
            &cookie,
            &page,
            &action,
            &format!("value={field}+%3Cb%3E"),
        )
        .await;
        assert_eq!(response.status, StatusCode::SEE_OTHER);
        assert_eq!(response.headers[header::LOCATION], url);
    }
    let french = get(&app, &url, &cookie).await;
    assert_eq!(french.html.matches("&lt;b&gt;").count(), 4);
    assert!(!french.html.contains("<b>"));
    // A valid 64 KiB correction can expand to three times that size as form data.
    let description = format!("{base}/fr-ca/text/overview/lock");
    let full = format!("value={}", "%26".repeat(65_536));
    let changed = submit(&app, &cookie, &french, &description, &full).await;
    assert_eq!(changed.status, StatusCode::SEE_OTHER);
    let too_large = submit(&app, &cookie, &french, &description, &format!("{full}A")).await;
    assert_eq!(too_large.status, StatusCode::BAD_REQUEST);
    let changed = get(&app, &url, &cookie).await;
    assert!(changed.html.contains(&"&amp;".repeat(65_536)));
    assert!(
        get(&app, &format!("{base}?language=de"), &cookie)
            .await
            .html
            .contains("A &lt; B")
    );
    let bad = get(&app, &format!("{base}?language=%3Cscript%3E"), &cookie).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert!(!bad.html.contains("<script>"));
}
