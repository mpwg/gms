// SPDX-License-Identifier: AGPL-3.0-or-later

//! #51. GMS metadata preferences and manual corrections, with local sessions
//! and synthetic translations. No provider requests are made over HTTP.

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use gms_store::{
    accounts,
    api_keys::{self, MasterKey},
    catalog::{self, Item},
    metadata::{self, Field, Provider, Translation},
    sessions::{self, Device, Login},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const LANGUAGE: &str = "/Gms/Preferences/MetadataLanguage";

async fn login(pool: &PgPool, name: &str) -> Login {
    sessions::authenticate(
        pool,
        name,
        "fixture".into(),
        Device {
            id: name,
            name: "Tablet",
        },
    )
    .await
    .unwrap()
}

struct Catalog {
    app: Router,
    admin: Login,
    viewer: Login,
    library: Uuid,
    item: Uuid,
}

impl Catalog {
    async fn new(pool: &PgPool) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let actor = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let user = accounts::create_user(pool, actor, "Lee", "fixture".into())
            .await
            .unwrap();
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(kind,name) VALUES ('movies','Cinema') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        accounts::set_grant(pool, actor, user, library, true)
            .await
            .unwrap();
        let item = catalog::create_item(
            &mut pool.acquire().await.unwrap(),
            library,
            Item::Movie,
            "Base",
        )
        .await
        .unwrap();
        Self {
            app,
            admin: login(pool, "Robin").await,
            viewer: login(pool, "Lee").await,
            library,
            item,
        }
    }

    async fn request(
        &self,
        token: Option<&str>,
        path: &str,
        body: Option<Value>,
        expected: StatusCode,
    ) -> Value {
        let (mut request, body) = match body {
            Some(body) => (
                Request::post(path).header(header::CONTENT_TYPE, "application/json"),
                Body::from(body.to_string()),
            ),
            None => (Request::get(path), Body::empty()),
        };
        if let Some(token) = token {
            request = request.header(
                header::AUTHORIZATION,
                format!(r#"MediaBrowser Token="{token}""#),
            );
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{path}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 64 * 1024).await.unwrap();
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

    fn policy(&self) -> String {
        format!("/Admin/Libraries/{}/TextPolicy", self.library)
    }

    fn text(&self) -> String {
        format!("/Admin/Items/{}/Text", self.item)
    }

    async fn save(&self, path: &str, body: Value) {
        self.request(
            Some(&self.admin.token),
            path,
            Some(body),
            StatusCode::NO_CONTENT,
        )
        .await;
    }

    async fn fields(&self) -> Value {
        self.request(Some(&self.admin.token), &self.text(), None, StatusCode::OK)
            .await
    }
}

fn text<'a>(language: &'a str, field: Field, value: &'a str) -> Translation<'a> {
    Translation {
        language,
        field,
        value,
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_explicit_null_clears_the_current_viewers_language(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let actor = c.admin.session.user_id;
    let viewer = c.viewer.session.user_id;
    metadata::configure(&pool, actor, c.library, "de", &["en"], &[Provider::Tmdb])
        .await
        .unwrap();
    metadata::ingest(
        &pool,
        actor,
        c.item,
        Provider::Tmdb,
        &[
            text("de", Field::Title, "Die Brücke"),
            text("de-CH", Field::Title, "D Brugg"),
        ],
    )
    .await
    .unwrap();
    let token = Some(c.viewer.token.as_str());
    c.request(
        token,
        LANGUAGE,
        Some(json!({"Language":"de-CH"})),
        StatusCode::NO_CONTENT,
    )
    .await;
    for bad in [
        json!({}),
        json!([null]),
        json!({"Language":"de_CH"}),
        json!({"Language":null,"UserId":actor}),
    ] {
        c.request(token, LANGUAGE, Some(bad), StatusCode::BAD_REQUEST)
            .await;
    }
    let title = async |user| {
        metadata::fields(&pool, user, c.item)
            .await
            .unwrap()
            .remove(0)
            .value
    };
    assert_eq!(title(viewer).await, "D Brugg");
    assert_eq!(title(actor).await, "Die Brücke");
    c.request(
        token,
        LANGUAGE,
        Some(json!({"Language":null})),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(title(viewer).await, "Die Brücke");
}

fn policy() -> Value {
    json!({"DefaultLanguage":"de","Fallbacks":["en"],"Providers":["tmdb","tvdb"]})
}

fn field<'a>(fields: &'a Value, name: &str) -> &'a Value {
    let field = fields
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["Field"] == name)
        .unwrap();
    assert_eq!(field.as_object().unwrap().len(), 6);
    assert!(field["UpdatedAt"].as_str().unwrap().ends_with('Z'));
    field
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn admin_inspects_language_and_provider_per_field_and_unlocks_the_latest_import(
    pool: PgPool,
) {
    let c = Catalog::new(&pool).await;
    let actor = c.admin.session.user_id;
    c.save(&c.policy(), policy()).await;
    metadata::ingest(
        &pool,
        actor,
        c.item,
        Provider::Tmdb,
        &[
            text("de", Field::Title, "Die Brücke"),
            text("en", Field::Overview, "A crossing."),
            text("en", Field::OriginalTitle, "Bridge"),
        ],
    )
    .await
    .unwrap();
    metadata::ingest(
        &pool,
        actor,
        c.item,
        Provider::Tvdb,
        &[
            text("de", Field::Title, "Brücke"),
            text("de", Field::Overview, "Ein Übergang."),
            text("fr", Field::Title, "Le pont"),
        ],
    )
    .await
    .unwrap();
    let initial = c.fields().await;
    assert_eq!(initial.as_array().unwrap().len(), 3);
    for (name, language, value, source) in [
        ("Title", "de", "Die Brücke", "tmdb"),
        ("Overview", "de", "Ein Übergang.", "tvdb"),
        ("OriginalTitle", "en", "Bridge", "tmdb"),
    ] {
        let row = field(&initial, name);
        assert_eq!(row["Value"], value);
        assert_eq!(row["Language"], language);
        assert_eq!(row["Source"], source);
        assert_eq!(row["Locked"], false);
    }
    let mut reversed = policy();
    reversed["Providers"] = json!(["tvdb", "tmdb"]);
    c.save(&c.policy(), reversed).await;
    assert_eq!(field(&c.fields().await, "Title")["Value"], "Brücke");
    c.save(
        &c.text(),
        json!({"Field":"Title","Language":"de","Value":"Steg"}),
    )
    .await;
    c.save(
        &c.text(),
        json!({"Field":"Tagline","Language":"de","Value":"Hinüber!"}),
    )
    .await;
    let locked = c.fields().await;
    let title = field(&locked, "Title");
    assert_eq!(title["Locked"], true);
    assert_eq!(title["Source"], "manual");
    assert_eq!(title["Value"], "Steg");
    metadata::ingest(
        &pool,
        actor,
        c.item,
        Provider::Tvdb,
        &[
            text("de", Field::Title, "Neue Brücke"),
            text("de", Field::Overview, "Über den Fluss."),
        ],
    )
    .await
    .unwrap();
    let refreshed = c.fields().await;
    assert_eq!(field(&refreshed, "Title"), title);
    assert_eq!(field(&refreshed, "Overview")["Value"], "Über den Fluss.");
    c.save(LANGUAGE, json!({"Language":"fr"})).await;
    assert_eq!(field(&c.fields().await, "Title")["Value"], "Le pont");
    c.save(LANGUAGE, json!({"Language":null})).await;
    let unlock = format!("{}/Unlock", c.text());
    // Neither a different language nor an incomplete request can release this lock.
    c.save(&unlock, json!({"Field":"Title","Language":"fr"}))
        .await;
    c.request(
        Some(&c.admin.token),
        &unlock,
        Some(json!({"Language":"de"})),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(field(&c.fields().await, "Title"), title);
    c.save(&unlock, json!({"Field":"Title","Language":"de"}))
        .await;
    let released = c.fields().await;
    assert_eq!(field(&released, "Title")["Value"], "Neue Brücke");
    assert_eq!(field(&released, "Title")["Locked"], false);
    assert_eq!(field(&released, "Title")["Source"], "tvdb");
    assert_eq!(field(&released, "Tagline")["Locked"], true);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn service_tokens_cannot_set_preferences_and_viewers_cannot_edit_or_read_admin_fields(
    pool: PgPool,
) {
    let mut c = Catalog::new(&pool).await;
    let master = MasterKey::new([67; 32]);
    let actor = c.admin.session.user_id;
    api_keys::create(&pool, actor, &master, "Manager")
        .await
        .unwrap();
    let keys = api_keys::list(&pool, actor, &master).await.unwrap();
    c.app = c.app.layer(Extension(Arc::new(master)));
    let unlock = format!("{}/Unlock", c.text());
    let change = json!({"Field":"Title","Language":"de","Value":"Test"});
    let release = json!({"Field":"Title","Language":"de"});
    for (path, body) in [
        (LANGUAGE.to_owned(), Some(json!({"Language":"de"}))),
        (c.policy(), Some(policy())),
        (c.text(), None),
        (c.text(), Some(change.clone())),
        (unlock.clone(), Some(release.clone())),
    ] {
        for token in [None, Some(keys[0].token.as_str())] {
            c.request(token, &path, body.clone(), StatusCode::UNAUTHORIZED)
                .await;
        }
        if path != LANGUAGE {
            c.request(Some(&c.viewer.token), &path, body, StatusCode::FORBIDDEN)
                .await;
        }
    }
    let admin = Some(c.admin.token.as_str());
    for (path, body) in [
        (
            c.policy(),
            json!({"DefaultLanguage":"de","Fallbacks":[],"Providers":["unknown"]}),
        ),
        (
            c.policy(),
            json!({"DefaultLanguage":"-","Fallbacks":[],"Providers":["tmdb"]}),
        ),
        (
            c.policy(),
            json!({"DefaultLanguage":"de","Providers":["tmdb"]}),
        ),
        (
            c.text(),
            json!({"Field":"Unknown","Language":"de","Value":"Bad"}),
        ),
        (
            c.text(),
            json!({"Field":{"Title":null},"Language":"de","Value":"Bad"}),
        ),
        (
            c.text(),
            json!({"Field":"Title","Language":"de_CH","Value":"Bad"}),
        ),
        (c.text(), json!({"Language":"de","Value":"Bad"})),
        (
            c.text(),
            json!({"Field":"Title","Language":"de","Value":"Bad","Source":"tmdb"}),
        ),
        (c.text(), release),
        (unlock, change),
        ("/Admin/Items/invalid/Text".to_owned(), json!({})),
    ] {
        c.request(admin, &path, Some(body), StatusCode::BAD_REQUEST)
            .await;
    }
    assert_eq!(c.fields().await, json!([]));
    pool.close().await;
    c.request(admin, &c.text(), None, StatusCode::SERVICE_UNAVAILABLE)
        .await;
    c.request(
        Some(&c.viewer.token),
        LANGUAGE,
        Some(json!({"Language":null})),
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
}
