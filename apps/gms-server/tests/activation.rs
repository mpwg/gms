// SPDX-License-Identifier: AGPL-3.0-or-later

//! #45 tests the GMS-only administrator action and one-time browser flow.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use gms_store::{
    accounts,
    sessions::{self, Device, Login},
};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

#[test]
fn links_use_only_a_canonical_trusted_origin() {
    for origin in [
        "https://media.example.test/",
        "https://media.example.test:8443",
        "http://127.0.0.1:8096",
        "http://[::1]:8096",
        "http://localhost",
    ] {
        assert!(origin.parse::<gms_server::PublicOrigin>().is_ok());
    }
    for invalid in [
        "http://media.example.test",
        "https://user@media.example.test",
        "https://media.example.test/other",
        "https://media.example.test?query",
        "https://media.example.test/#anchor",
        "https://media.example.test:65536",
        "https://media.example.test\"value",
        "file:///tmp",
        "ftp://media.example.test",
        "http://localhost.example.test",
        "https://",
        "",
    ] {
        assert!(invalid.parse::<gms_server::PublicOrigin>().is_err());
    }
}

async fn login(pool: &PgPool, name: &str, password: &str) -> Result<Login, sessions::SessionError> {
    sessions::authenticate(
        pool,
        name,
        password.into(),
        Device {
            id: "tablet",
            name: "Tablet",
        },
    )
    .await
}

async fn page(
    app: &Router,
    method: &str,
    path: &str,
    actor: Option<&Login>,
    form: Option<&str>,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "untrusted.example.test")
        .header("X-Forwarded-Host", "untrusted.example.test");
    if let Some(login) = actor {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{}""#, login.token),
        );
    }
    let body = if let Some(form) = form {
        request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        Body::from(form.to_owned())
    } else {
        Body::empty()
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    if status != StatusCode::NOT_FOUND {
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
        assert!(
            response.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
        assert!(!response.headers().contains_key(header::SET_COOKIE));
    }
    let body = String::from_utf8(
        to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!body.contains("untrusted.example"));
    (status, body)
}

struct TestAccounts {
    app: Router,
    admin: Login,
    reader: Login,
    user: Uuid,
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn issuing_requires_an_administrator_and_the_configured_origin(pool: PgPool) {
    let f = fixture(&pool).await;
    let path = format!("/Admin/Users/{}/Activation", f.user);
    for (actor, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(&f.reader), StatusCode::FORBIDDEN),
        (Some(&f.admin), StatusCode::SERVICE_UNAVAILABLE),
    ] {
        assert_eq!(page(&f.app, "POST", &path, actor, None).await.0, expected);
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM activation_tokens")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn password_confirmation_and_admin_assignment_leave_no_reusable_grant(pool: PgPool) {
    let f = fixture(&pool).await;
    let token = gms_store::activation::issue(&pool, f.admin.session.user_id, f.user)
        .await
        .unwrap();
    let url = format!("/activate/{token}");
    let password_path = format!("/Admin/Users/{}/Password", f.user);
    let form = Some("password=direct&confirm=direct");
    for input in [
        "password=one&confirm=two",
        "password=&confirm=",
        "password=missing",
    ] {
        let (status, body) = page(&f.app, "POST", &url, None, Some(input)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!body.contains("one&") && !body.contains(&token));
    }
    for (actor, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(&f.reader), StatusCode::FORBIDDEN),
    ] {
        assert_eq!(
            page(&f.app, "POST", &password_path, actor, form).await.0,
            expected
        );
    }
    let remains: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM activation_tokens WHERE user_id=$1)")
            .bind(f.user)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(remains);
    assert_eq!(
        page(&f.app, "POST", &password_path, Some(&f.admin), form)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        page(
            &f.app,
            "POST",
            &url,
            None,
            Some("password=late&confirm=late")
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert!(login(&pool, "Lee", "direct").await.is_ok());
    assert!(login(&pool, "Lee", "late").await.is_err());
}

async fn fixture(pool: &PgPool) -> TestAccounts {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let owner = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let user = accounts::create_user(pool, owner, "Lee", "fixture".into())
        .await
        .unwrap();
    TestAccounts {
        app,
        admin: login(pool, "Robin", "fixture").await.unwrap(),
        reader: login(pool, "Lee", "fixture").await.unwrap(),
        user,
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn administrator_issues_one_url_and_only_one_submission_can_set_the_password(pool: PgPool) {
    let mut f = fixture(&pool).await;
    let origin = "https://media.example.test:8443"
        .parse::<gms_server::PublicOrigin>()
        .unwrap();
    f.app = f.app.layer(axum::Extension(origin));
    let path = format!("/Admin/Users/{}/Activation", f.user);
    let (status, body) = page(&f.app, "POST", &path, Some(&f.admin), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<svg "));
    let token = body
        .split_once(r#"href="https://media.example.test:8443/activate/"#)
        .unwrap()
        .1
        .split_once('"')
        .unwrap()
        .0;
    assert_eq!(token.len(), 64);
    let url = format!("/activate/{token}");
    for method in ["HEAD", "GET", "GET"] {
        let (status, form) = page(&f.app, method, &url, None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!form.contains(token));
        if method == "GET" {
            assert!(form.contains(r#"type="password""#));
            assert!(form.contains(r#"method="post""#));
        }
    }
    let (first, second) = tokio::join!(
        page(
            &f.app,
            "POST",
            &url,
            None,
            Some("password=first&confirm=first")
        ),
        page(
            &f.app,
            "POST",
            &url,
            None,
            Some("password=second&confirm=second")
        ),
    );
    assert_ne!(first.0, second.0);
    for ((status, body), password) in [(first, "first"), (second, "second")] {
        assert!(matches!(status, StatusCode::OK | StatusCode::BAD_REQUEST));
        assert_eq!(
            login(&pool, "Lee", password).await.is_ok(),
            status == StatusCode::OK
        );
        for forbidden in [password, token, "<a ", "<form", "/Admin"] {
            assert!(!body.contains(forbidden));
        }
    }
    assert!(login(&pool, "Lee", "fixture").await.is_err());
}
