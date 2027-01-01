// SPDX-License-Identifier: AGPL-3.0-or-later

//! GMS #52. Only administrator sessions can inspect or change image sources.
//! All provider images and accounts are synthetic.

use std::sync::Arc;

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use gms_store::{
    accounts,
    api_keys::{self, MasterKey},
    artwork::{
        self,
        Kind::{self, Backdrop, Primary},
        Provider::{Fanart, Tmdb, Tvdb},
    },
    catalog::{self, Item},
    sessions::{self, Device, Login},
};
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

#[path = "support/images.rs"]
mod images;
use images::{jpeg, png};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn get(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).unwrap()
}

fn post(path: &str, mime: &str, bytes: impl Into<Body>) -> Request<Body> {
    Request::post(path)
        .header(header::CONTENT_TYPE, mime)
        .body(bytes.into())
        .unwrap()
}

fn empty_post(path: &str) -> Request<Body> {
    Request::post(path).body(Body::empty()).unwrap()
}

async fn request(
    app: &Router,
    token: Option<&str>,
    mut req: Request<Body>,
    expected: StatusCode,
) -> Value {
    if let Some(token) = token {
        req.headers_mut().insert(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{token}""#).parse().unwrap(),
        );
    }
    let path = format!("{} {}", req.method(), req.uri());
    let reply = app.clone().oneshot(req).await.unwrap();
    assert_eq!(reply.status(), expected, "{path}");
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
    let (parts, body) = reply.into_parts();
    let bytes = to_bytes(body, 2048).await.unwrap();
    if expected == StatusCode::OK {
        assert_eq!(
            parts.headers[header::CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
        serde_json::from_slice(&bytes).unwrap()
    } else {
        assert!(bytes.is_empty());
        Value::Null
    }
}

async fn login(pool: &PgPool, name: &str, password: String) -> TestResult<Login> {
    Ok(sessions::authenticate(
        pool,
        name,
        password,
        Device {
            id: name,
            name: "Tablet",
        },
    )
    .await?)
}

struct Catalog {
    app: Router,
    admin: Login,
    policy: String,
    item: Uuid,
    library: Uuid,
}

impl Catalog {
    async fn new(pool: &PgPool) -> TestResult<Self> {
        let app = gms_server::router(pool.clone()).await?;
        let password = Uuid::new_v4().to_string();
        accounts::setup_admin(pool, "Robin", password.clone()).await?;
        let admin = login(pool, "Robin", password).await?;
        let mut db = pool.acquire().await?;
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(kind,name) VALUES ('movies','Cinema') RETURNING id",
        )
        .fetch_one(&mut *db)
        .await?;
        let dir = tempfile::tempdir()?;
        let root = catalog::register_root(&mut db, library, dir.path().to_str().unwrap()).await?;
        let item = catalog::create_item(&mut db, library, Item::Movie, "Amber").await?;
        let edition = catalog::edition(&mut db, item, "Original").await?;
        let file = Uuid::new_v4();
        catalog::save_file(&mut db, library, root, file, "Amber.mp4").await?;
        catalog::link_file(&mut db, edition, file).await?;
        let policy = format!("/Admin/Libraries/{library}/ArtworkPolicy");
        Ok(Self {
            app,
            admin,
            policy,
            item,
            library,
        })
    }

    fn path(&self, kind: &str) -> String {
        format!("/Admin/Items/{}/Artwork/{kind}", self.item.simple())
    }

    async fn send(&self, req: Request<Body>, expected: StatusCode) -> Value {
        request(&self.app, Some(&self.admin.token), req, expected).await
    }

    async fn selected(
        &self,
        pool: &PgPool,
        kind: Kind,
        source: &str,
        asset: Option<&str>,
        bytes: &[u8],
    ) -> Value {
        let name = match kind {
            Primary => "Primary",
            Backdrop => "bAckDroP",
        };
        let status = self.send(get(&self.path(name)), StatusCode::OK).await;
        let stored = artwork::get(pool, self.admin.session.user_id, self.item, kind, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.data.as_deref(), Some(bytes));
        assert_eq!(
            status,
            serde_json::json!({
                "Tag": stored.tag.simple().to_string(),
                "Source": source,
                "Asset": asset,
                "UpdatedAt": stored.updated_at,
                "Locked": source == "manual"
            })
        );
        assert!(status["UpdatedAt"].as_str().unwrap().ends_with('Z'));
        status
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn anonymous_calls_are_rejected_before_path_or_body_validation(pool: PgPool) {
    let app = gms_server::router(pool).await.unwrap();
    let path = "/Admin/Items/invalid/Artwork/Primary";
    for req in [
        get(path),
        empty_post(path),
        empty_post(&format!("{path}/Unlock")),
        empty_post("/Admin/Libraries/invalid/ArtworkPolicy"),
    ] {
        request(&app, None, req, StatusCode::UNAUTHORIZED).await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn manual_poster_survives_refresh_and_unlock_shows_the_latest_preferred_source(
    pool: PgPool,
) -> TestResult {
    let c = Catalog::new(&pool).await?;
    let path = c.path("pRiMaRy");
    c.send(get(&path), StatusCode::NOT_FOUND).await;
    let actor = c.admin.session.user_id;
    artwork::ingest(&pool, actor, c.item, Primary, Tmdb, "poster", &png()).await?;
    artwork::ingest(&pool, actor, c.item, Primary, Tvdb, "cover", &jpeg()).await?;
    artwork::ingest(&pool, actor, c.item, Backdrop, Fanart, "sky", &png()).await?;
    c.selected(&pool, Primary, "tmdb", Some("poster"), &png())
        .await;
    c.send(
        post(
            &c.policy,
            "application/json",
            r#"{"Providers":["fanart","tvdb","tmdb"]}"#,
        ),
        StatusCode::NO_CONTENT,
    )
    .await;
    let prior = c
        .selected(&pool, Primary, "tvdb", Some("cover"), &jpeg())
        .await;
    let background = c
        .selected(&pool, Backdrop, "fanart", Some("sky"), &png())
        .await;
    c.send(post(&path, "image/png", png()), StatusCode::NO_CONTENT)
        .await;
    let locked = c.selected(&pool, Primary, "manual", None, &png()).await;
    assert_ne!(prior["Tag"], locked["Tag"]);
    artwork::ingest(
        &pool,
        actor,
        c.item,
        Primary,
        Fanart,
        "dawn",
        &images::gray(240),
    )
    .await?;
    c.send(post(&path, "image/png", png()), StatusCode::NO_CONTENT)
        .await;
    assert_eq!(
        c.selected(&pool, Primary, "manual", None, &png()).await,
        locked
    );
    c.send(
        empty_post(&format!("{path}/Unlock")),
        StatusCode::NO_CONTENT,
    )
    .await;
    let latest = c
        .selected(&pool, Primary, "fanart", Some("dawn"), &images::gray(240))
        .await;
    assert_ne!(latest["Tag"], locked["Tag"]);
    assert_eq!(
        c.selected(&pool, Backdrop, "fanart", Some("sky"), &png())
            .await,
        background
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn viewer_grants_and_service_tokens_do_not_grant_administrative_access(
    pool: PgPool,
) -> TestResult {
    let mut c = Catalog::new(&pool).await?;
    let actor = c.admin.session.user_id;
    let password = Uuid::new_v4().to_string();
    let viewer = accounts::create_user(&pool, actor, "Lee", password.clone()).await?;
    accounts::set_grant(&pool, actor, viewer, c.library, true).await?;
    let session = login(&pool, "Lee", password).await?;
    let master = MasterKey::new([67; 32]);
    api_keys::create(&pool, actor, &master, "Manager").await?;
    let keys = api_keys::list(&pool, actor, &master).await?;
    c.app = c.app.layer(Extension(Arc::new(master)));
    let path = c.path("Backdrop");
    c.send(post(&path, "image/jpeg", jpeg()), StatusCode::NO_CONTENT)
        .await;
    let original = c.selected(&pool, Backdrop, "manual", None, &jpeg()).await;
    assert!(
        artwork::get(&pool, viewer, c.item, Backdrop, false)
            .await?
            .is_some()
    );
    for (token, status) in [
        (keys[0].token.as_str(), StatusCode::UNAUTHORIZED),
        (session.token.as_str(), StatusCode::FORBIDDEN),
    ] {
        for req in [
            get(&path),
            post(&path, "image/png", png()),
            empty_post(&format!("{path}/Unlock")),
            post(&c.policy, "application/json", r#"{"Providers":["tmdb"]}"#),
            empty_post("/Admin/Items/not-an-id/Artwork/Other"),
        ] {
            request(&c.app, Some(token), req, status).await;
        }
    }
    assert_eq!(
        c.selected(&pool, Backdrop, "manual", None, &jpeg()).await,
        original
    );
    accounts::set_grant(&pool, actor, viewer, c.library, false).await?;
    assert!(
        artwork::get(&pool, viewer, c.item, Backdrop, false)
            .await?
            .is_none()
    );
    pool.close().await;
    c.send(get(&path), StatusCode::SERVICE_UNAVAILABLE).await;
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_paths_and_policy_inputs_are_rejected_without_unlocking(
    pool: PgPool,
) -> TestResult {
    let c = Catalog::new(&pool).await?;
    let path = c.path("Primary");
    c.send(post(&path, "image/png", png()), StatusCode::NO_CONTENT)
        .await;
    for invalid in [
        r#"{}"#,
        r#"[["tmdb"]]"#,
        r#"{"Providers":[]}"#,
        r#"{"Providers":["tvdb","tvdb"]}"#,
        r#"{"Providers":["unknown"]}"#,
        r#"{"Providers":[{"tmdb":null}]}"#,
        r#"{"Providers":"fanart"}"#,
        r#"{"Providers":["tmdb"],"LibraryId":null}"#,
        r#"{"Providers":["tmdb"],"Providers":["tvdb"]}"#,
    ] {
        c.send(
            post(&c.policy, "application/json", invalid),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    for req in [
        get("/Admin/Items/invalid/Artwork/Primary"),
        get(&c.path("Logo")),
        post(&c.path("Banner"), "image/png", png()),
        empty_post(&c.path("Other/Unlock")),
        post(
            "/Admin/Libraries/bad/ArtworkPolicy",
            "application/json",
            r#"{"Providers":["tmdb"]}"#,
        ),
        post(
            &format!("{path}/Unlock"),
            "application/json",
            r#"{"ImageType":"Backdrop"}"#,
        ),
    ] {
        c.send(req, StatusCode::BAD_REQUEST).await;
    }
    c.selected(&pool, Primary, "manual", None, &png()).await;
    Ok(())
}

// Insert 128 JPEG comments after SOI (ITU-T T.81, Annex B). The size of
// each comment, including its length field, fits in a 16-bit segment.
fn large_jpeg(size: usize) -> Vec<u8> {
    let mut data = jpeg();
    let mut padding = size - data.len();
    let tail = data.split_off(2);
    for remaining in (1..=128).rev() {
        let count = padding / remaining;
        data.extend([0xff, 0xfe]);
        data.extend(u16::try_from(count - 2).unwrap().to_be_bytes());
        data.resize(data.len() + count - 4, b' ');
        padding -= count;
    }
    data.extend(tail);
    assert_eq!(data.len(), size);
    data
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upload_uses_the_actual_format_and_enforces_the_eight_mib_limit(
    pool: PgPool,
) -> TestResult {
    let c = Catalog::new(&pool).await?;
    let path = c.path("Backdrop");
    c.send(post(&path, "image/png", png()), StatusCode::NO_CONTENT)
        .await;
    let mut conflicting = post(&path, "image/png", png());
    conflicting
        .headers_mut()
        .append(header::CONTENT_TYPE, "image/jpeg".parse()?);
    for req in [
        Request::post(&path).body(Body::from(png()))?,
        conflicting,
        post(&path, "image/jpeg", png()),
        post(&path, "image/png", jpeg()),
        post(&path, "image/svg+xml", "<svg/>"),
        post(&path, "image/png-extra", png()),
    ] {
        c.send(req, StatusCode::UNSUPPORTED_MEDIA_TYPE).await;
    }
    for bad in [vec![], png()[..30].to_vec(), b"<svg/>".to_vec()] {
        c.send(post(&path, "image/png", bad), StatusCode::BAD_REQUEST)
            .await;
    }
    c.selected(&pool, Backdrop, "manual", None, &png()).await;
    let limit = 8 * 1024 * 1024;
    c.send(
        post(&path, "image/jpeg", large_jpeg(limit)),
        StatusCode::NO_CONTENT,
    )
    .await;
    let before = c.send(get(&path), StatusCode::OK).await;
    c.send(
        post(&path, "image/jpeg", large_jpeg(limit + 1)),
        StatusCode::PAYLOAD_TOO_LARGE,
    )
    .await;
    assert_eq!(c.send(get(&path), StatusCode::OK).await, before);
    let image = artwork::get(&pool, c.admin.session.user_id, c.item, Backdrop, false)
        .await?
        .unwrap();
    assert_eq!(image.length, 8_388_608);
    Ok(())
}
