// SPDX-License-Identifier: AGPL-3.0-or-later

//! #85. Browser forms disclose an integration key only on issuance.

use super::{
    Body, Library, ORIGIN, Page, PgPool, Request, Router, ServiceExt, StatusCode, get, header,
    send, sign_in, submit, web,
};
use axum::Extension;
use gms_store::api_keys::MasterKey;
use std::sync::Arc;

const KEYS: &str = "/admin/server/keys";
const NEW: &str = "/admin/server/keys/new";

fn configured(movie: &Library) -> Router {
    web(movie).layer(Extension(Arc::new(MasterKey::new([42; 32]))))
}

fn issued(page: &Page) -> &str {
    assert_eq!(page.status, StatusCode::OK);
    assert_eq!(page.headers[header::CACHE_CONTROL], "no-store");
    let token = page
        .html
        .split_once("<code>")
        .expect("missing new key")
        .1
        .split_once("</code>")
        .unwrap()
        .0;
    assert!(token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(page.html.matches(token).count(), 1);
    assert!(
        page.headers
            .values()
            .all(|h| !h.to_str().unwrap().contains(token))
    );
    token
}

async fn probe(app: &Router, token: &str) -> StatusCode {
    app.clone()
        .oneshot(
            Request::get("/System/Configuration")
                .header(
                    header::AUTHORIZATION,
                    format!(r#"MediaBrowser Token="{token}""#),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn keys_survive_reload_and_unrelated_edits_without_being_shown_again(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = configured(&movie);
    let cookie = sign_in(&app).await;
    let empty = get(&app, KEYS, &cookie).await;
    assert_eq!(empty.status, StatusCode::OK);
    let first = submit(&app, &cookie, &empty, NEW, "app=Library+%3Ctest%3E").await;
    let token = issued(&first);
    let saved = get(&app, KEYS, &cookie).await;
    assert_eq!(saved.headers[header::CACHE_CONTROL], "no-store");
    assert!(saved.html.contains("Library &lt;test&gt;"));
    assert!(!saved.html.contains("<test>") && !saved.html.contains(token));
    let second = submit(&app, &cookie, &saved, NEW, "app=Other").await;
    let other = issued(&second);
    assert!(!second.html.contains(token));
    assert!(token != other);
    let cookie = sign_in(&app).await;
    let list = get(&app, KEYS, &cookie).await;
    assert!(!list.html.contains(token) && !list.html.contains(other));
    let user = format!("/admin/users/{}", movie.user);
    let detail = get(&app, &user, &cookie).await;
    let edit = submit(
        &app,
        &cookie,
        &detail,
        &format!("{user}/language"),
        "language=de-CH",
    )
    .await;
    assert_eq!(edit.status, StatusCode::SEE_OTHER);
    assert_eq!(probe(&app, token).await, StatusCode::OK);
    assert_eq!(probe(&app, other).await, StatusCode::OK);
    let id: i64 = sqlx::query_scalar("SELECT id FROM api_keys WHERE app='Other'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let path = format!("{KEYS}/{id}/revoke");
    let unconfigured = submit(&web(&movie), &cookie, &list, &path, "").await;
    assert_eq!(unconfigured.status, StatusCode::SERVICE_UNAVAILABLE);
    let denied = send(
        &app,
        &path,
        &cookie,
        ORIGIN,
        Some(format!("proof={}", list.proof_for(NEW))),
    )
    .await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert_eq!(probe(&app, other).await, StatusCode::OK);
    let revoked = submit(&app, &cookie, &list, &path, "").await;
    assert_eq!(revoked.status, StatusCode::SEE_OTHER);
    assert_eq!(revoked.headers[header::LOCATION], KEYS);
    assert_eq!(probe(&app, other).await, StatusCode::UNAUTHORIZED);
    assert_eq!(probe(&app, token).await, StatusCode::OK);
    let remaining = get(&app, KEYS, &cookie).await;
    assert!(remaining.html.contains("Library &lt;test&gt;") && !remaining.html.contains(&path));
    assert!(!remaining.html.contains(token) && !remaining.html.contains(other));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn browser_access_valid_proofs_and_an_operator_key_are_required(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = configured(&movie);
    let cookie = sign_in(&app).await;
    let list = get(&app, KEYS, &cookie).await;
    let client = Library::login(&pool, "Robin", "phone").await;
    for token in [&client.token, &movie.login.token] {
        let forged = format!("__Host-gms-admin={token}");
        assert_eq!(get(&app, KEYS, &forged).await.status, StatusCode::SEE_OTHER);
        assert_eq!(
            submit(&app, &forged, &list, NEW, "app=Forged").await.status,
            StatusCode::FORBIDDEN
        );
    }
    let invalid = send(
        &app,
        NEW,
        &cookie,
        ORIGIN,
        Some("proof=invalid&app=Forged".into()),
    )
    .await;
    assert_eq!(invalid.status, StatusCode::FORBIDDEN);
    for data in [
        "app=+",
        "app=Example&app=Other",
        "app=Example&token=unexpected",
    ] {
        assert_eq!(
            submit(&app, &cookie, &list, NEW, data).await.status,
            StatusCode::BAD_REQUEST
        );
    }
    let unconfigured = web(&movie);
    for page in [
        get(&unconfigured, KEYS, &cookie).await,
        submit(&unconfigured, &cookie, &list, NEW, "app=Unused").await,
    ] {
        assert_eq!(page.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(page.headers[header::CACHE_CONTROL], "no-store");
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM api_keys")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}
