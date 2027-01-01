// SPDX-License-Identifier: AGPL-3.0-or-later

//! #33. Replay the sanitized Jellyfin 12.4.0 observations documented in
//! contracts/reference/README.md against the local GMS HTTP router.
//! Includes separate reads of the stored favorite after both writes.

#[path = "../../../xtask/src/bin/fixtures/clips.rs"]
mod clips;

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use gms_store::{
    accounts,
    catalog::{self, Item},
    scan,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const REFERENCE: &str = include_str!("../../../contracts/reference/jellyfin-12.4.json");
const TITLES: &str =
    "/Items?recursive=true&includeItemTypes=Movie,Series&sortBy=SortName&sortOrder=Ascending";

async fn library(
    pool: &PgPool,
    admin: Uuid,
    root: &Path,
    kind: &str,
    relative: &str,
    clip: Vec<u8>,
) -> (Uuid, Uuid) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, clip).unwrap();
    let library =
        sqlx::query_scalar("INSERT INTO libraries(kind,name) VALUES ($1,$2) RETURNING id")
            .bind(kind)
            .bind(root.file_name().unwrap().to_str().unwrap())
            .fetch_one(pool)
            .await
            .unwrap();
    let root_id = catalog::register_root(
        &mut pool.acquire().await.unwrap(),
        library,
        root.to_str().unwrap(),
    )
    .await
    .unwrap();
    scan::scan_root(pool, admin, root_id).await.unwrap();
    let file = sqlx::query_scalar(
        "SELECT id FROM media_files WHERE root_id = $1 AND relative_path = $2 AND available",
    )
    .bind(root_id)
    .bind(relative)
    .fetch_one(pool)
    .await
    .unwrap();
    (library, file)
}

struct Response {
    status: u16,
    content_type: String,
    body: Value,
}

async fn send(
    app: &Router,
    authorization: &str,
    method: &str,
    uri: &str,
    payload: Option<Value>,
) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, authorization);
    let body = if let Some(value) = payload {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(value.to_string())
    } else {
        Body::empty()
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    Response {
        status: parts.status.as_u16(),
        content_type: parts.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .to_owned(),
        body: serde_json::from_slice(&bytes).unwrap(),
    }
}

struct Replay {
    app: Router,
    aliases: HashMap<String, &'static str>,
    steps: Vec<Value>,
}

impl Replay {
    // Bind aliases to database identities before the first request. A swapped
    // movie/series ID or a profile for the wrong caller must fail comparison.
    fn id(&self, value: &Value) -> &'static str {
        let id = value["Id"].as_str().expect("missing response Id");
        self.aliases.get(id).expect("unknown response Id")
    }

    fn user(&self, value: &Value) -> Value {
        json!({"Id":self.id(value), "Name":value["Name"]})
    }

    fn detail(&self, value: &Value) -> Value {
        let data = &value["UserData"];
        json!({"Id":self.id(value), "UserData":{
            "IsFavorite":data["IsFavorite"],
            "PlaybackPositionTicks":data["PlaybackPositionTicks"]
        }})
    }

    async fn login(&mut self, step: &str, user: &str, password: String) -> String {
        let auth = format!(
            r#"MediaBrowser Client="GMS Replay", Device="Tablet", DeviceId="{user}-1", Version="1.0""#
        );
        let payload = json!({"Username":user, "Pw":password});
        let response = self
            .request(
                step,
                &auth,
                "POST",
                "/Users/AuthenticateByName",
                Some(payload),
            )
            .await;
        let token = response["AccessToken"]
            .as_str()
            .expect("missing login token");
        assert!(!token.is_empty());
        format!(r#"{auth}, Token="{token}""#)
    }

    async fn request(
        &mut self,
        name: &str,
        auth: &str,
        method: &str,
        uri: &str,
        payload: Option<Value>,
    ) -> Value {
        let response = send(&self.app, auth, method, uri, payload).await;
        let data = &response.body;
        let mut ids = json!({});
        let mut state = json!({});
        // Project only explicit public fields. The login token, server IDs,
        // concrete URLs and all request headers stay out of the trace.
        let (path, body) = match uri {
            "/Users/AuthenticateByName" => {
                ids["/body/User/Id"] = json!("user");
                (uri, json!({"User":self.user(&data["User"])}))
            }
            "/Users/Me" => {
                ids["/body/Id"] = json!("user");
                (uri, self.user(data))
            }
            TITLES => {
                let items: Vec<_> = data["Items"]
                    .as_array()
                    .expect("missing Items")
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        ids[format!("/body/Items/{i}/Id")] = json!("item");
                        json!({"Id":self.id(item), "Name":item["Name"], "Type":item["Type"]})
                    })
                    .collect();
                (
                    "/Items",
                    json!({"Items":items, "TotalRecordCount":data["TotalRecordCount"]}),
                )
            }
            _ if uri.starts_with("/Items/") => {
                let body = if response.status == 404 {
                    json!({"status":data["status"],"title":data["title"],"type":data["type"]})
                } else {
                    ids["/body/Id"] = json!("item");
                    self.detail(data)
                };
                ("/Items/{itemId}", body)
            }
            _ => {
                let id = uri
                    .strip_prefix("/UserFavoriteItems/")
                    .expect("unexpected request");
                let check = send(&self.app, auth, "GET", &format!("/Items/{id}"), None).await;
                assert_eq!(check.status, 200, "{name} follow-up GET");
                state = self.detail(&check.body);
                ids["/state/Id"] = json!("item");
                (
                    "/UserFavoriteItems/{itemId}",
                    json!({"IsFavorite": data["IsFavorite"]}),
                )
            }
        };
        self.steps.push(json!({
            "name": name, "method":method, "path":path, "transport":"http",
            "status":response.status, "headers":{"Content-Type":response.content_type},
            "body":body, "state":state, "ids":ids
        }));
        response.body
    }
}

fn verify(steps: &[Value]) {
    let reference: Value = serde_json::from_str(REFERENCE).unwrap();
    let expected = reference["steps"].as_array().unwrap();
    assert_eq!(steps.len(), expected.len());
    for (actual, expected) in steps.iter().zip(expected) {
        assert_eq!(
            actual.as_object().unwrap().len(),
            expected.as_object().unwrap().len(),
            "unexpected field count for step {}",
            expected["name"]
        );
        for (field, value) in expected.as_object().unwrap() {
            assert!(
                actual.get(field) == Some(value),
                "Jellyfin 12.4.0 step {} differs in {field}",
                expected["name"]
            );
        }
    }
}

fn export(steps: &[Value]) {
    let Some(path) = std::env::var_os("GMS_OBSERVATION_PATH") else {
        return;
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let output = root.join(path);
    let parent = output.parent().unwrap().canonicalize().unwrap();
    assert!(
        parent.starts_with(root.join("target").canonicalize().unwrap()),
        "expected an output directory under target"
    );
    let file = fs::File::create_new(parent.join(output.file_name().unwrap())).unwrap();
    let trace = json!({"source":"gms","version":env!("CARGO_PKG_VERSION"),"steps":steps});
    serde_json::to_writer_pretty(file, &trace).unwrap();
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn jellyfin_12_4_accounts_catalog_and_favorites(pool: PgPool) {
    let app = gms_server::router(pool.clone()).await.unwrap();
    let all_password = Uuid::new_v4().to_string();
    let movie_password = Uuid::new_v4().to_string();
    let admin = accounts::setup_admin(&pool, "All", all_password.clone())
        .await
        .unwrap();
    let reader = accounts::create_user(&pool, admin, "Movies", movie_password.clone())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (movies, mp4) = library(
        &pool,
        admin,
        &root.join("Movies"),
        "movies",
        "Amber (2025)/Amber (2025).mp4",
        clips::amber_mp4(),
    )
    .await;
    let (shows, mkv) = library(
        &pool,
        admin,
        &root.join("Shows"),
        "shows",
        "Blue (2025)/Season 01/Blue (2025) - S01E01.mkv",
        clips::blue_mkv(),
    )
    .await;
    accounts::set_grant(&pool, admin, reader, movies, true)
        .await
        .unwrap();
    let mut db = pool.acquire().await.unwrap();
    let movie = catalog::create_item(&mut db, movies, Item::Movie, "Amber (2025)")
        .await
        .unwrap();
    let series = catalog::create_item(&mut db, shows, Item::Series, "Blue")
        .await
        .unwrap();
    let season_id = catalog::create_item(
        &mut db,
        shows,
        Item::Season {
            series_id: series,
            number: 1,
        },
        "Season 1",
    )
    .await
    .unwrap();
    let episode = catalog::create_item(
        &mut db,
        shows,
        Item::Episode {
            season_id,
            number: 1,
        },
        "Episode 1",
    )
    .await
    .unwrap();
    for (item, file) in [(movie, mp4), (episode, mkv)] {
        let edition = catalog::edition(&mut db, item, "Original").await.unwrap();
        catalog::link_file(&mut db, edition, file).await.unwrap();
    }
    drop(db);
    let aliases = HashMap::from(
        [
            (admin, "admin"),
            (reader, "restricted"),
            (movie, "movie"),
            (series, "series"),
        ]
        .map(|(id, alias)| (id.simple().to_string(), alias)),
    );
    let mut replay = Replay {
        app,
        aliases,
        steps: Vec::new(),
    };
    let all = replay.login("login-all", "All", all_password).await;
    replay
        .request("profile-all", &all, "GET", "/Users/Me", None)
        .await;
    let titles = replay.request("list-all", &all, "GET", TITLES, None).await;
    let movie_id = titles["Items"][0]["Id"].as_str().unwrap();
    let series_id = titles["Items"][1]["Id"].as_str().unwrap();
    let movie_url = format!("/Items/{movie_id}");
    let favorite = format!("/UserFavoriteItems/{movie_id}");
    replay.request("movie", &all, "GET", &movie_url, None).await;
    replay
        .request("favorite", &all, "POST", &favorite, None)
        .await;
    let movies = replay.login("login-movies", "Movies", movie_password).await;
    replay
        .request("list-movies", &movies, "GET", TITLES, None)
        .await;
    replay
        .request("unchanged-favorite", &movies, "GET", &movie_url, None)
        .await;
    replay
        .request(
            "denied-series",
            &movies,
            "GET",
            &format!("/Items/{series_id}"),
            None,
        )
        .await;
    replay
        .request("unfavorite", &all, "DELETE", &favorite, None)
        .await;
    verify(&replay.steps);
    export(&replay.steps);
}
