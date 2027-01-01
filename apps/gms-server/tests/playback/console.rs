// SPDX-License-Identifier: AGPL-3.0-or-later

//! Browser access, live playback and independent form proofs.

use super::{
    Body, HeaderMap, Library, Login, PgPool, Request, Router, ServiceExt, StatusCode, header,
    report, to_bytes,
};
use gms_server::PublicOrigin;

const HOST: &str = "cinema.example.test";
const ORIGIN: &str = "https://cinema.example.test";
const LOGIN: &str = "/admin/sign-in";
const LOGOUT: &str = "/admin/sign-out";

fn web(movie: &Library) -> Router {
    movie
        .app
        .clone()
        .layer(axum::Extension(ORIGIN.parse::<PublicOrigin>().unwrap()))
}

struct Page {
    status: StatusCode,
    headers: HeaderMap,
    html: String,
}

impl Page {
    fn cookie(&self, name: &str) -> String {
        let header = self
            .headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap())
            .find(|v| v.starts_with(name))
            .expect("missing cookie");
        assert!(
            header.contains("HttpOnly")
                && header.contains("Secure")
                && header.contains("SameSite=Strict")
                && header.contains("Path=/")
        );
        assert!(!header.contains("Domain="));
        header.split(';').next().unwrap().to_string()
    }
    fn proof_for(&self, action: &str) -> String {
        let form = self
            .html
            .split_once(&format!("action=\"{action}\""))
            .unwrap_or_else(|| panic!("missing form for {action}"))
            .1
            .split_once("</form>")
            .unwrap()
            .0;
        form.split_once("name=\"proof\" value=\"")
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0
            .to_string()
    }
    fn proof(&self) -> String {
        let nonce = self
            .html
            .split_once("name=\"proof\" value=\"")
            .expect("form proof")
            .1
            .split_once('"')
            .unwrap()
            .0;
        assert_eq!(nonce.len(), 64);
        nonce.to_string()
    }
}

async fn submit(app: &Router, cookie: &str, source: &Page, path: &str, data: &str) -> Page {
    let mut form = format!("proof={}", source.proof_for(path));
    if !data.is_empty() {
        form.push('&');
        form.push_str(data);
    }
    send(app, path, cookie, ORIGIN, Some(form)).await
}

async fn send(app: &Router, path: &str, cookie: &str, origin: &str, form: Option<String>) -> Page {
    let mut request = Request::builder().uri(path).header(header::HOST, HOST);
    if !cookie.is_empty() {
        request = request.header(header::COOKIE, cookie);
    }
    let body = if let Some(form) = form {
        request = request
            .method("POST")
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        Body::from(form)
    } else {
        Body::empty()
    };
    let result = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let (parts, body) = result.into_parts();
    Page {
        status: parts.status,
        headers: parts.headers,
        html: String::from_utf8(to_bytes(body, 1024 * 1024).await.unwrap().to_vec()).unwrap(),
    }
}

async fn get(app: &Router, path: &str, cookie: &str) -> Page {
    send(app, path, cookie, ORIGIN, None).await
}

async fn start(app: &Router, user: &str) -> Page {
    let page = get(app, LOGIN, "").await;
    assert_eq!(page.status, StatusCode::OK);
    // Fetch serializes Origin as null on a form POST from a no-referrer document.
    assert_eq!(page.headers[header::REFERRER_POLICY], "same-origin");
    let form = format!("username={user}&password=fixture&proof={}", page.proof());
    send(
        app,
        LOGIN,
        &page.cookie("__Host-gms-start="),
        ORIGIN,
        Some(form),
    )
    .await
}

async fn sign_in(app: &Router) -> String {
    let login = start(app, "Robin").await;
    assert_eq!(login.status, StatusCode::SEE_OTHER);
    assert_eq!(login.headers[header::LOCATION], "/admin");
    login.cookie("__Host-gms-admin=")
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn dashboard_tracks_real_direct_play_then_forgets_the_stopped_stream(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let probe = movie.get_json(&movie.info()).await;
    assert!(!get(&app, "/admin", &cookie).await.html.contains("Amber"));
    report(&movie, movie.item, &probe, "/Sessions/Playing", 0).await;
    let url = format!(
        "{}&PlaySessionId={}",
        movie.url(".mp4"),
        probe["PlaySessionId"].as_str().unwrap()
    );
    assert_eq!(
        movie.read("GET", &url, Some("bytes=0-8"), None).await.0,
        StatusCode::PARTIAL_CONTENT
    );
    let live = get(&app, "/admin", &cookie).await;
    assert_eq!(live.status, StatusCode::OK);
    for marker in ["Amber", "Lee", "tablet", "Direct Play", "Films"] {
        assert!(live.html.contains(marker), "missing {marker}");
    }
    for private in [
        cookie.split_once('=').unwrap().1,
        &movie.login.token,
        movie.dir.path().to_str().unwrap(),
        probe["PlaySessionId"].as_str().unwrap(),
    ] {
        assert!(!live.html.contains(private));
    }
    assert_eq!(live.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(live.headers[header::REFERRER_POLICY], "same-origin");
    assert!(
        live.headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    report(&movie, movie.item, &probe, "/Sessions/Playing/Stopped", 1).await;
    assert!(!get(&app, "/admin", &cookie).await.html.contains("Amber"));
}

const PAGES: [&str; 5] = [
    "/admin",
    "/admin/libraries",
    "/admin/users",
    "/admin/migration",
    "/admin/server",
];

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn known_addresses_and_client_sessions_never_grant_browser_access(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    assert_eq!(start(&app, "Lee").await.status, StatusCode::FORBIDDEN);
    let Login { token, .. } = Library::login(&pool, "Robin", "phone").await;
    for session in [&movie.login.token, &token] {
        let cookie = format!("__Host-gms-admin={session}");
        for path in PAGES {
            let page = get(&app, path, &cookie).await;
            assert_eq!(page.status, StatusCode::SEE_OTHER);
            assert_eq!(page.headers[header::LOCATION], LOGIN);
            assert!(!page.html.contains("Films"));
        }
        let forged = send(&app, LOGOUT, &cookie, ORIGIN, Some("proof=invalid".into())).await;
        assert!(!forged.status.is_success() && !forged.status.is_redirection());
        assert!(
            gms_store::sessions::resolve(&pool, session, None)
                .await
                .is_ok()
        );
    }
    let cookie = sign_in(&app).await;
    for path in PAGES {
        let page = get(&app, path, &cookie).await;
        assert_eq!(page.status, StatusCode::OK);
        assert!(page.html.contains("aria-current=\"page\""));
        assert!(page.html.contains("name=\"viewport\""));
        for link in PAGES {
            assert!(page.html.contains(&format!("href=\"{link}\"")));
        }
        assert!(!page.html.contains("<script") && !page.html.contains("<video"));
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn form_proofs_are_bound_to_origin_session_and_action(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let challenge = get(&app, LOGIN, "").await;
    assert_eq!(challenge.status, StatusCode::OK);
    let pre = challenge.cookie("__Host-gms-start=");
    let login = format!(
        "username=Robin&password=fixture&proof={}",
        challenge.proof()
    );
    for (cookie, origin) in [("", ORIGIN), (&pre[..], "https://other.example.test")] {
        assert_eq!(
            send(&app, LOGIN, cookie, origin, Some(login.clone()))
                .await
                .status,
            StatusCode::FORBIDDEN
        );
    }
    let cookie = sign_in(&app).await;
    let other = sign_in(&app).await;
    let form = format!("proof={}", get(&app, "/admin", &cookie).await.proof());
    for (cookies, origin, data) in [
        (cookie.clone(), ORIGIN, "proof=invalid".to_string()),
        (
            cookie.clone(),
            ORIGIN,
            format!("proof={}", challenge.proof()),
        ),
        (cookie.clone(), "https://other.example.test", form.clone()),
        (other, ORIGIN, form.clone()),
        (format!("{cookie}; {cookie}"), ORIGIN, form.clone()),
    ] {
        let denied = send(&app, LOGOUT, &cookies, origin, Some(data)).await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN);
        assert!(!denied.html.is_empty());
    }
    assert_eq!(get(&app, "/admin", &cookie).await.status, StatusCode::OK);
    let logout = send(&app, LOGOUT, &cookie, ORIGIN, Some(form)).await;
    assert_eq!(logout.status, StatusCode::SEE_OTHER);
    assert_eq!(
        get(&app, "/admin", &cookie).await.status,
        StatusCode::SEE_OTHER
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn console_requires_configured_origin_and_keeps_malformed_forms_private(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    assert_eq!(
        get(&movie.app, LOGIN, "").await.status,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let app = web(&movie);
    for (host, method, expected) in [
        ("other.example.test", "GET", StatusCode::MISDIRECTED_REQUEST),
        (HOST, "POST", StatusCode::FORBIDDEN),
    ] {
        let request = Request::builder()
            .uri(LOGIN)
            .method(method)
            .header(header::HOST, host)
            .header("X-Forwarded-Host", HOST)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("username=Robin&password=fixture&proof=test"))
            .unwrap();
        let reply = app.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status(), expected);
        assert!(reply.headers().get(header::SET_COOKIE).is_none());
    }
    let cookie = sign_in(&app).await;
    for path in [LOGIN, LOGOUT] {
        let page = send(
            &app,
            path,
            &cookie,
            ORIGIN,
            Some("private-input=1&proof=test".into()),
        )
        .await;
        assert_eq!(page.status, StatusCode::BAD_REQUEST);
        assert!(page.html.contains("role=\"alert\""));
        assert!(!page.html.contains("private-input"));
        assert_eq!(get(&app, "/admin", &cookie).await.status, StatusCode::OK);
    }
    sqlx::query("UPDATE libraries SET name=$1")
        .bind("<b>Film & 'TV'</b>")
        .execute(&pool)
        .await
        .unwrap();
    let page = get(&app, "/admin/libraries", &cookie).await;
    assert!(
        page.html
            .contains("&lt;b&gt;Film &amp; &#39;TV&#39;&lt;/b&gt;")
    );
    assert!(!page.html.contains("<b>Film"));
}

#[path = "console/keys.rs"]
mod keys;
#[path = "console/libraries.rs"]
mod libraries;
#[path = "console/migration.rs"]
mod migration;
#[path = "console/server.rs"]
mod server;
#[path = "console/titles.rs"]
mod titles;
#[path = "console/users.rs"]
mod users;

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn empty_console_survives_a_stopped_worker_and_reports_the_outage(pool: PgPool) {
    let app = gms_server::router(pool.clone())
        .await
        .unwrap()
        .layer(axum::Extension(ORIGIN.parse::<PublicOrigin>().unwrap()));
    gms_store::accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let process = super::worker::Running::start(&root);
    let socket = process.socket();
    let app = app.layer(axum::Extension(gms_server::Hls::new(root, socket.clone())));
    let cookie = sign_in(&app).await;
    assert!(
        get(&app, "/admin/server", &cookie)
            .await
            .html
            .contains("Reachable")
    );
    drop(process);
    for path in ["/admin", "/admin/server"] {
        let page = get(&app, path, &cookie).await;
        assert_eq!(page.status, StatusCode::OK);
        assert!(page.html.contains("HLS worker") && page.html.contains("Unavailable"));
        assert!(!page.html.contains(socket.to_str().unwrap()));
        assert!(!page.html.contains("class=\"live\"") && !page.html.contains("Remux"));
    }
    assert!(
        get(&app, "/admin", &cookie)
            .await
            .html
            .contains("No active streams.")
    );
    assert!(
        get(&app, "/admin/libraries", &cookie)
            .await
            .html
            .contains("No libraries configured.")
    );
}
