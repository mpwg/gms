// SPDX-License-Identifier: AGPL-3.0-or-later

//! Seerr 3.5.2 used a freshly generated application token to request
//! Jellyfin 12.4.0 GetMediaFolders before scanning a selected library.

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use gms_store::api_keys::{self, MasterKey};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const FOLDERS: &str = "/Library/MediaFolders";

struct Reader {
    app: Router,
    actor: Uuid,
    id: i64,
    token: String,
    movies: Uuid,
    shows: Uuid,
}

impl Reader {
    async fn new(pool: &PgPool) -> Self {
        let master = Arc::new(MasterKey::new([67; 32]));
        let app = gms_server::router(pool.clone())
            .await
            .unwrap()
            .layer(Extension(master.clone()));
        let actor: Uuid = sqlx::query_scalar(
            "INSERT INTO users(username,role,enabled) VALUES ('Owner','admin',true) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let create = async |name: &str, kind: &str| {
            sqlx::query_scalar::<_, Uuid>(
                "INSERT INTO libraries(name,kind) VALUES ($1,$2) RETURNING id",
            )
            .bind(name)
            .bind(kind)
            .fetch_one(pool)
            .await
            .unwrap()
        };
        let movies = create("Features", "movies").await;
        let shows = create("Episodes", "shows").await;
        api_keys::create(pool, actor, &master, "Seerr")
            .await
            .unwrap();
        let keys = api_keys::list(pool, actor, &master).await.unwrap();
        Self {
            app,
            actor,
            id: keys[0].id,
            token: keys[0].token.clone(),
            movies,
            shows,
        }
    }

    async fn get(&self, route: &str, expected: StatusCode) -> Value {
        let auth = format!(
            r#"MediaBrowser Client="Seerr", Device="Seerr", DeviceId="player", Version="3.5.2", Token="{}""#,
            self.token
        );
        let request = Request::builder()
            .uri(route)
            .header(header::AUTHORIZATION, auth)
            .body(Body::empty())
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "GET {route}");
        if expected != StatusCode::OK {
            return Value::Null;
        }
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn an_application_name_does_not_confer_its_creators_permissions(pool: PgPool) {
    let reader = Reader::new(&pool).await;
    reader.get(FOLDERS, StatusCode::FORBIDDEN).await;
    reader.get("/Users/Me", StatusCode::UNAUTHORIZED).await;
    reader.get("/Auth/Keys", StatusCode::UNAUTHORIZED).await;
    api_keys::revoke(&pool, reader.actor, &reader.token)
        .await
        .unwrap();
    reader.get(FOLDERS, StatusCode::UNAUTHORIZED).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn sync_returns_only_the_explicitly_granted_media_folders(pool: PgPool) {
    let reader = Reader::new(&pool).await;
    let grant = async |ids: &[Uuid]| {
        api_keys::set_catalog_libraries(&pool, reader.actor, reader.id, ids)
            .await
            .unwrap()
    };
    grant(&[reader.movies]).await;
    let page = reader.get(FOLDERS, StatusCode::OK).await;
    assert_eq!(page["TotalRecordCount"], 1);
    let movie = &page["Items"][0];
    assert_eq!(movie["CollectionType"], "movies");
    assert_eq!(movie["Id"], reader.movies.simple().to_string());
    assert_eq!(movie["Name"], "Features");
    assert!(movie.get("Path").is_none());
    assert!(movie.get("UserData").is_none());
    reader
        .get("/Library/VirtualFolders", StatusCode::FORBIDDEN)
        .await;
    reader.get("/Users/Me", StatusCode::UNAUTHORIZED).await;
    reader
        .get(
            &format!("{FOLDERS}?UserId={}", reader.actor),
            StatusCode::FORBIDDEN,
        )
        .await;
    grant(&[reader.movies, reader.shows]).await;
    let page = reader.get(FOLDERS, StatusCode::OK).await;
    assert_eq!(page["TotalRecordCount"], 2);
    assert_eq!(page["Items"][0]["Id"], reader.shows.simple().to_string());
    assert_eq!(page["Items"][0]["CollectionType"], "tvshows");
    let page = reader
        .get(&format!("{FOLDERS}?StartIndex=1&Limit=1"), StatusCode::OK)
        .await;
    assert_eq!(page["TotalRecordCount"], 2);
    assert_eq!(page["StartIndex"], 1);
    assert_eq!(page["Items"], json!([movie]));
    grant(&[]).await;
    reader.get(FOLDERS, StatusCode::FORBIDDEN).await;
    grant(&[reader.movies]).await;
    api_keys::revoke(&pool, reader.actor, &reader.token)
        .await
        .unwrap();
    reader.get(FOLDERS, StatusCode::UNAUTHORIZED).await;
}
