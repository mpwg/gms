// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use serde_json::json;

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use gms_store::{
    accounts::{self, Role},
    quick_connect as qc,
    sessions::{self, Device},
};
use provider::tests::{TestProvider, settings};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const SITE: &str = "https://media.example";

#[tokio::test]
async fn manual_discovery_checks_metadata_and_keys_without_authorizing_a_browser() {
    let site = signed(&TestProvider::new());
    assert_eq!(site.discovery_status(), None);
    site.check_discovery().await.unwrap();
    assert_eq!(site.discovery_status(), Some(true));
    let _all = site.0.requests.acquire_many(8).await.unwrap();
    assert_eq!(
        site.check_discovery().await,
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    assert_eq!(site.discovery_status(), Some(true));
}

#[test]
fn config_uses_a_trusted_https_origin_without_contacting_the_provider() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("provider.json");
    let load = |value: &str, origin: &str| {
        std::fs::write(&path, value).unwrap();
        Oidc::from_file(&path, &origin.parse().unwrap())
    };
    let config = json!({"issuer": "https://login.example/realm/", "client_id": "media", "client_secret": "local-secret"});
    assert!(load(&config.to_string(), SITE).is_ok());
    assert!(load(&config.to_string(), "http://localhost:9000").is_err());
    for (field, bad) in [
        ("client_id", " "),
        ("client_secret", ""),
        ("redirect_uri", "https://elsewhere.test/"),
        ("issuer", "http://localhost"),
        ("issuer", "https://user@login.example"),
        ("issuer", "https://login.example?query"),
        ("issuer", "https://login.example/#fragment"),
        ("issuer", "https://login.example/../realm"),
        ("issuer", "https://login.example/realm\n"),
    ] {
        let mut edited = config.clone();
        edited[field] = json!(bad);
        let Err(error) = load(&edited.to_string(), SITE) else {
            panic!("accepted {field}")
        };
        assert!(!error.contains("local-secret"));
    }
    assert!(load(&format!("{config}{}", " ".repeat(16384)), SITE).is_err());
}

const HOST: &str = "media.example";
const EMAIL: &str = "local@example.org";
const CREDENTIALS: &str = "username=Robin&password=existing-password";

struct Fixture {
    app: Router,
    idp: TestProvider,
    user: Uuid,
    owner: Uuid,
}

fn signed(idp: &TestProvider) -> Oidc {
    let settings = settings();
    let mut http = Transport::new(&settings.issuer.parse().unwrap()).unwrap();
    http.fixture = Some(idp.clone());
    Oidc::new(SITE.parse().unwrap(), settings, http)
}

async fn setup(pool: &PgPool) -> Fixture {
    let idp = TestProvider::new();
    let app = crate::router(pool.clone())
        .await
        .unwrap()
        .layer(Extension(signed(&idp)));
    let owner = accounts::setup_admin(pool, "Admin", "local-password".into())
        .await
        .unwrap();
    let user = accounts::create_user(pool, owner, "Robin", "existing-password".into())
        .await
        .unwrap();
    Fixture {
        app,
        idp,
        user,
        owner,
    }
}

async fn request(
    app: &Router,
    path: &str,
    cookie: &str,
    body: Option<&str>,
    host: &str,
    origin: &str,
) -> Response {
    let mut request = Request::builder().uri(path).header(header::HOST, host);
    if !cookie.is_empty() {
        request = request.header(header::COOKIE, cookie);
    }
    if body.is_some() {
        request = request
            .method("POST")
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    app.clone()
        .oneshot(
            request
                .body(Body::from(body.unwrap_or("").to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn get(app: &Router, path: &str, cookie: &str) -> Response {
    request(app, path, cookie, None, HOST, SITE).await
}

async fn post(app: &Router, path: &str, cookie: &str, form: &str) -> Response {
    request(app, path, cookie, Some(form), HOST, SITE).await
}

async fn text(response: Response) -> String {
    String::from_utf8(
        to_bytes(response.into_body(), 32 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

fn location(response: &Response) -> &str {
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    response.headers()[header::LOCATION].to_str().unwrap()
}

fn cookie(response: &Response) -> String {
    assert_eq!(
        response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .count(),
        1
    );
    let value = response.headers()[header::SET_COOKIE].to_str().unwrap();
    for flag in [
        "__Host-gms-oidc=",
        "Secure",
        "HttpOnly",
        "SameSite=Lax",
        "Path=/",
        "Max-Age=300",
    ] {
        assert!(value.contains(flag), "missing {flag}");
    }
    value.split(';').next().unwrap().into()
}

impl Fixture {
    async fn start(&self, path: &str, subject: &str, email: &str) -> (String, String) {
        let start = get(&self.app, path, "").await;
        let url: Url = location(&start).parse().unwrap();
        assert_eq!(url.host_str(), Some("login.example"));
        let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
        let code = self.idp.authorize_with_email(&url, subject, email);
        let path = format!("/oidc/callback?state={state}&code={code}");
        (cookie(&start), path)
    }

    async fn confirm(&self, path: &str, subject: &str, email: &str) -> (String, String) {
        let (first, callback) = self.start(path, subject, email).await;
        let ready = get(&self.app, &callback, &first).await;
        assert_eq!(location(&ready), "/oidc/confirm");
        let grant = cookie(&ready);
        assert_ne!(first, grant);
        let response = get(&self.app, "/oidc/confirm", &grant).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::REFERRER_POLICY], "same-origin");
        let html = text(response).await;
        assert!(!html.contains(email) && !html.contains("test-secret") && !html.contains("/admin"));
        let proof = html
            .split_once("name=\"proof\" value=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        assert_eq!(proof.len(), 64);
        (grant, format!("proof={proof}"))
    }

    async fn link(&self) {
        let (cookie, proof) = self.confirm("/oidc/link", "X", EMAIL).await;
        let response = post(
            &self.app,
            "/oidc/link",
            &cookie,
            &format!("{proof}&{CREDENTIALS}"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers()[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        assert!(text(response).await.contains("Account linked"));
    }
}

fn client() -> qc::Client<'static> {
    qc::Client {
        app_name: "Player",
        app_version: "1",
        device: Device {
            id: "tablet",
            name: "Tablet",
        },
    }
}

async fn no_sessions(pool: &PgPool) {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn returning_subject_with_new_email_approves_only_the_requested_device(pool: PgPool) {
    let f = setup(&pool).await;
    f.link().await;
    no_sessions(&pool).await;
    let challenge = post_json(&f.app, "/QuickConnect/Initiate", json!({})).await;
    let secret = challenge["Secret"].as_str().unwrap();
    let code = challenge["Code"].as_str().unwrap();
    let (cookie, proof) = f.confirm("/oidc/login", "X", "new@example.org").await;
    assert!(!qc::state(&pool, secret).await.unwrap().authenticated);
    let form = format!("{proof}&code={code}");
    let result = post(&f.app, "/oidc/login", &cookie, &form).await;
    assert_eq!(result.status(), StatusCode::OK);
    let html = text(result).await;
    assert!(
        html.contains("Device approved")
            && !html.contains("AccessToken")
            && !html.contains("/admin")
    );
    no_sessions(&pool).await;
    let login = post_json(
        &f.app,
        "/Users/AuthenticateWithQuickConnect",
        json!({"Secret":secret}),
    )
    .await;
    let token = login["AccessToken"].as_str().unwrap();
    let session = sessions::resolve(&pool, token, Some("tablet"))
        .await
        .unwrap();
    assert_eq!(session.user_id, f.user);
    assert_eq!(session.role, Role::User);
    assert_eq!(session.external_id, "tablet");
    assert!(sessions::resolve_admin(&pool, token).await.is_err());
    assert!(qc::exchange(&pool, secret, client()).await.is_err());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn matching_email_never_authorizes_a_different_subject_or_issuer(pool: PgPool) {
    let f = setup(&pool).await;
    f.link().await;
    let challenge = qc::initiate(&pool, client()).await.unwrap();
    for subject in ["Y", "X"] {
        if subject == "X" {
            // Simulate an existing link to a different provider before the switch.
            sqlx::query("UPDATE oidc_identities SET issuer='https://other.example/realm'")
                .execute(&pool)
                .await
                .unwrap();
        }
        let (cookie, proof) = f.confirm("/oidc/login", subject, EMAIL).await;
        let form = format!("{proof}&code={}", challenge.code);
        assert_eq!(
            post(&f.app, "/oidc/login", &cookie, &form).await.status(),
            StatusCode::FORBIDDEN
        );
        assert!(
            !qc::state(&pool, &challenge.secret)
                .await
                .unwrap()
                .authenticated
        );
        assert!(
            qc::exchange(&pool, &challenge.secret, client())
                .await
                .is_err()
        );
    }
    no_sessions(&pool).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn callback_requires_the_original_browser_and_one_unexpired_matching_state(pool: PgPool) {
    let f = setup(&pool).await;
    let (secret, path) = f.start("/oidc/link", "X", EMAIL).await;
    let (other, _) = f.start("/oidc/login", "Y", EMAIL).await;
    let duplicate = format!("{secret}; {other}");
    for wrong in ["", &other, &duplicate] {
        assert_eq!(
            get(&f.app, &path, wrong).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        get(&f.app, &path.replace("state=", "state=wrong"), &secret)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let (a, b) = tokio::join!(get(&f.app, &path, &secret), get(&f.app, &path, &secret));
    let mut codes = [a.status().as_u16(), b.status().as_u16()];
    codes.sort();
    assert_eq!(codes, [303, 403]);
    let (secret, path) = f.start("/oidc/link", "X", EMAIL).await;
    let error = format!("{path}&error=denied&error_description=private-data");
    let response = get(&f.app, &error, &secret).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!text(response).await.contains("private-data"));
    assert_eq!(
        get(&f.app, &path, &secret).await.status(),
        StatusCode::FORBIDDEN
    );
    let (secret, path) = f.start("/oidc/link", "X", EMAIL).await;
    let wrong = format!("{path}&iss=https://other.example");
    assert_eq!(
        get(&f.app, &wrong, &secret).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get(&f.app, &path, &secret).await.status(),
        StatusCode::FORBIDDEN
    );
    no_sessions(&pool).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn link_checks_origin_action_and_local_password_then_consumes_the_form(pool: PgPool) {
    let f = setup(&pool).await;
    let app = &f.app;
    let path = "/oidc/link";
    let (cookie, proof) = f.confirm(path, "X", EMAIL).await;
    let form = format!("{proof}&{CREDENTIALS}");
    let other = "other.example";
    assert_eq!(
        request(app, path, &cookie, Some(&form), other, SITE)
            .await
            .status(),
        StatusCode::MISDIRECTED_REQUEST
    );
    assert_eq!(
        request(
            app,
            path,
            &cookie,
            Some(&form),
            HOST,
            "https://other.example"
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(app, path, &cookie, &format!("proof=n&{CREDENTIALS}"))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(app, "/oidc/login", &cookie, &format!("{proof}&code=012345"))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let wrong = format!("{proof}&username=Robin&password=incorrect");
    assert_eq!(
        post(app, path, &cookie, &wrong).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(app, path, &cookie, &form).await.status(),
        StatusCode::FORBIDDEN
    );
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM oidc_identities")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(links, 0);
    no_sessions(&pool).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn local_login_survives_provider_outage_and_missing_configuration(pool: PgPool) {
    let f = setup(&pool).await;
    f.link().await;
    let app = crate::router(pool.clone()).await.unwrap();
    for path in [
        "/oidc/link",
        "/oidc/login",
        "/oidc/confirm",
        "/oidc/callback",
    ] {
        assert_eq!(get(&app, path, "").await.status(), StatusCode::NOT_FOUND);
    }
    password_sign_in(&app, f.user).await;
    // A loopback listener that closes every connection without a TLS handshake.
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url: Url = format!("https://{}", socket.local_addr().unwrap())
        .parse()
        .unwrap();
    let mut config = settings();
    config.issuer = url.origin().ascii_serialization();
    let site = Oidc::new(SITE.parse().unwrap(), config, Transport::new(&url).unwrap());
    let app = app.layer(Extension(site));
    let task = tokio::spawn(async move {
        let _ = socket.accept().await.unwrap();
    });
    let offline = get(&app, "/oidc/login", "").await;
    assert_eq!(offline.status(), StatusCode::SERVICE_UNAVAILABLE);
    let message = text(offline).await;
    assert!(message.contains("Local sign-in") && !message.contains("127.0.0.1"));
    task.await.unwrap();
    password_sign_in(&app, f.user).await;
}

async fn password_sign_in(app: &Router, expected: Uuid) -> serde_json::Value {
    let result = post_json(
        app,
        "/Users/AuthenticateByName",
        json!({"Username":"Robin","Pw":"existing-password"}),
    )
    .await;
    assert_eq!(result["User"]["Id"], expected.simple().to_string());
    assert_eq!(result["User"]["Policy"]["IsAdministrator"], false);
    result
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn linked_provider_failure_preserves_film_only_access_without_creating_an_admin(
    pool: PgPool,
) {
    let f = setup(&pool).await;
    let films: Uuid = sqlx::query_scalar(
        "INSERT INTO libraries(name, kind) VALUES ('Films','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO libraries(name, kind) VALUES ('TV','shows')")
        .execute(&pool)
        .await
        .unwrap();
    accounts::set_grant(&pool, f.owner, f.user, films, true)
        .await
        .unwrap();
    f.link().await;
    f.idp.disconnect();
    assert_eq!(
        get(&f.app, "/oidc/login", "").await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let result = password_sign_in(&f.app, f.user).await;
    let policy = &result["User"]["Policy"];
    assert_eq!(policy["EnableAllFolders"], false);
    assert_eq!(
        policy["EnabledFolders"],
        json!([films.simple().to_string()])
    );
    let token = result["AccessToken"].as_str().unwrap();
    let request = Request::post("/Users/New")
        .header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser DeviceId="tablet",Token="{token}""#),
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"Name":"Unexpected"}).to_string()))
        .unwrap();
    let response = f.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM users),(SELECT count(*) FROM oidc_identities)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (2, 1));
}

async fn post_json(app: &Router, path: &str, payload: serde_json::Value) -> serde_json::Value {
    let request = Request::post(path)
        .header(
            header::AUTHORIZATION,
            r#"MediaBrowser Client="Player",Version="1",Device="Tablet",DeviceId="tablet""#,
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_str(&text(response).await).unwrap()
}

#[tokio::test(start_paused = true)]
async fn time_limits_apply_separately_to_redirects_and_confirmations() {
    use tokio::time::{Duration, advance};
    let site = signed(&TestProvider::new());
    let flows = &site.0.flows;
    let flow = provider::begin(&site.0.settings, &site.0.http)
        .await
        .unwrap();
    let first = flows
        .insert(
            Purpose::Link,
            Step::Redirect {
                state: flow.state.clone(),
                pending: Box::new(flow.pending),
            },
            None,
        )
        .unwrap();
    advance(Duration::from_secs(60)).await;
    let step = || {
        Step::Confirm(provider::Principal {
            issuer: settings().issuer,
            subject: "X".into(),
        })
    };
    let next = flows.insert(Purpose::Login, step(), None).unwrap();
    for _ in 2..128 {
        flows.insert(Purpose::Login, step(), None).unwrap();
    }
    assert_eq!(
        flows.insert(Purpose::Login, step(), None),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    advance(Duration::from_secs(240)).await;
    assert!(flows.exchange(&first, &flow.state).is_err());
    flows.insert(Purpose::Login, step(), None).unwrap();
    assert!(flows.view(&next).is_ok());
    assert!(flows.confirm(&next, Purpose::Link).is_err());
    assert!(flows.view(&next).is_ok());
    advance(Duration::from_secs(60)).await;
    assert!(flows.view(&next).is_err());
    assert!(flows.confirm(&next, Purpose::Login).is_err());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn head_requests_do_not_start_or_consume_the_browser_flow(pool: PgPool) {
    let f = setup(&pool).await;
    let (secret, path) = f.start("/oidc/link", "X", EMAIL).await;
    for url in ["/oidc/link", "/oidc/login", &path] {
        let request = Request::head(url)
            .header(header::HOST, HOST)
            .header(header::COOKIE, &secret)
            .body(Body::empty())
            .unwrap();
        let response = f.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert!(response.headers().get(header::SET_COOKIE).is_none());
    }
    assert_eq!(
        location(&get(&f.app, &path, &secret).await),
        "/oidc/confirm"
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_new_start_replaces_only_the_previous_flow_in_that_browser(pool: PgPool) {
    let f = setup(&pool).await;
    let (other, other_path) = f.start("/oidc/link", "Y", EMAIL).await;
    let (first, path) = f.start("/oidc/link", "X", EMAIL).await;
    let second = get(&f.app, "/oidc/login", &first).await;
    assert_ne!(cookie(&second), first);
    assert_eq!(
        get(&f.app, &path, &first).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        location(&get(&f.app, &other_path, &other).await),
        "/oidc/confirm"
    );
    no_sessions(&pool).await;
}
