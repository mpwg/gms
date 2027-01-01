// SPDX-License-Identifier: AGPL-3.0-or-later

//! #50. GMS administrator requests against a scanned synthetic media library.

use std::{fs, sync::Arc};

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use gms_store::{
    accounts,
    api_keys::{self, MasterKey},
    catalog::{self, Item},
    scan::scan_root,
    sessions::{self, Device, Login},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tempfile::TempDir;
use tower::ServiceExt;
use uuid::Uuid;

const PAGE: &str = "/Admin/Identification";
const ECHO: &str = "Echo (2025).mkv";
const MEDIA: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
    \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
    \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
    \xe1\x83\x9f\x81\x02";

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

async fn post(
    app: &Router,
    path: &str,
    token: Option<&str>,
    body: impl ToString,
    status: StatusCode,
) -> Value {
    let mut request = Request::post(path).header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{token}""#),
        );
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), status, "{path}");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 64 * 1024).await.unwrap();
    if status == StatusCode::OK {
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

struct Library {
    app: Router,
    admin: Login,
    id: Uuid,
    dir: TempDir,
}

impl Library {
    async fn new(pool: &PgPool, names: &[&str]) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let actor = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let admin = login(pool, "Robin").await;
        let id = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        for name in names {
            fs::write(dir.path().join(name), MEDIA).unwrap();
        }
        let root = catalog::register_root(
            &mut pool.acquire().await.unwrap(),
            id,
            dir.path().canonicalize().unwrap().to_str().unwrap(),
        )
        .await
        .unwrap();
        scan_root(pool, actor, root).await.unwrap();
        Self {
            app,
            admin,
            id,
            dir,
        }
    }

    async fn movie(&self, pool: &PgPool, name: &str) -> Uuid {
        let mut db = pool.acquire().await.unwrap();
        let item = catalog::create_item(&mut db, self.id, Item::Movie, name)
            .await
            .unwrap();
        sqlx::query("INSERT INTO premieres(item_id,premiere_at) VALUES ($1,'2025-01-15 00:00Z')")
            .bind(item)
            .execute(&mut *db)
            .await
            .unwrap();
        item
    }

    async fn request(&self, path: &str, body: impl ToString, status: StatusCode) -> Value {
        post(&self.app, path, Some(&self.admin.token), body, status).await
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ambiguous_names_require_a_current_candidate_and_retain_confirmation(pool: PgPool) {
    let library = Library::new(&pool, &[ECHO]).await;
    let file: Uuid = sqlx::query_scalar("SELECT id FROM media_files")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut candidates = [
        library.movie(&pool, "Echo").await,
        library.movie(&pool, "Echo").await,
    ];
    candidates.sort();
    let [first, second] = candidates;
    let page = library.request(PAGE, json!({}), StatusCode::OK).await;
    assert_eq!(
        page,
        json!({"Items":[{
            "FileId":file, "LibraryId":library.id, "RelativePath":ECHO,
            "Status":"Review", "Reason":"Ambiguous", "Incomplete":false,
            "Hints":[
                {"ItemId":first, "Evidence":"TitleYear", "Name":"Echo"},
                {"ItemId":second, "Evidence":"TitleYear", "Name":"Echo"}
            ]
        }], "Next":null})
    );
    let confirm = format!("/Admin/Files/{file}/Confirm");
    let unrelated = library.movie(&pool, "Other").await;
    library
        .request(
            &confirm,
            json!({"ItemId":unrelated}),
            StatusCode::BAD_REQUEST,
        )
        .await;
    assert_eq!(library.request(PAGE, json!({}), StatusCode::OK).await, page);
    let selection = json!({"ItemId":second});
    let result = library
        .request(&confirm, selection.clone(), StatusCode::OK)
        .await;
    let active = || {
        sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT e.item_id,e.id FROM gms_active_files f
             JOIN editions e ON e.id=f.edition_id WHERE f.file_id=$1",
        )
        .bind(file)
        .fetch_all(&pool)
    };
    let links = active().await.unwrap();
    let [(item, edition)] = links.as_slice() else {
        panic!("expected exactly one active cut")
    };
    assert_eq!(*item, second);
    assert_eq!(
        result,
        json!({
            "FileId":file, "Status":"Assigned", "ItemId":second, "EditionId":edition, "Evidence":"Manual"
        })
    );
    assert_eq!(
        library.request(&confirm, selection, StatusCode::OK).await,
        result
    );
    assert_eq!(
        library.request(PAGE, json!({}), StatusCode::OK).await,
        json!({"Items":[{
            "FileId":file, "LibraryId":library.id, "RelativePath":ECHO, "Status":"Assigned",
            "ItemId":second, "EditionId":edition, "Evidence":"Manual"
        }], "Next":null})
    );
    fs::remove_file(library.dir.path().join(ECHO)).unwrap();
    library
        .request(&confirm, json!({"ItemId":first}), StatusCode::CONFLICT)
        .await;
    assert_eq!(active().await.unwrap(), links);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_an_admin_session_and_valid_object_can_trigger_an_assignment(pool: PgPool) {
    let library = Library::new(&pool, &[ECHO]).await;
    let actor = library.admin.session.user_id;
    accounts::create_user(&pool, actor, "Alex", "fixture".into())
        .await
        .unwrap();
    let user = login(&pool, "Alex").await;
    accounts::set_grant(&pool, actor, user.session.user_id, library.id, true)
        .await
        .unwrap();
    let master = MasterKey::new([67; 32]);
    api_keys::create(&pool, actor, &master, "Manager")
        .await
        .unwrap();
    let keys = api_keys::list(&pool, actor, &master).await.unwrap();
    let app = library.app.clone().layer(Extension(Arc::new(master)));
    let item = library.movie(&pool, "Echo").await;
    let file: Uuid = sqlx::query_scalar("SELECT id FROM media_files")
        .fetch_one(&pool)
        .await
        .unwrap();
    let confirm = format!("/Admin/Files/{file}/Confirm");
    for (path, body) in [
        (PAGE, json!({})),
        (confirm.as_str(), json!({"ItemId":item})),
    ] {
        post(&app, path, None, &body, StatusCode::UNAUTHORIZED).await;
        post(
            &app,
            path,
            Some(&keys[0].token),
            &body,
            StatusCode::UNAUTHORIZED,
        )
        .await;
        post(&app, path, Some(&user.token), &body, StatusCode::FORBIDDEN).await;
        post(
            &app,
            path,
            Some(&user.token),
            "invalid",
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    for invalid in [
        "",
        "[]",
        "null",
        r#"{"Limit":0}"#,
        r#"{"Limit":101}"#,
        r#"{"Limit":null}"#,
        r#"{"Limit":10,"Limit":20}"#,
        r#"{"After":"bad"}"#,
        r#"{"UserId":1}"#,
    ] {
        library
            .request(PAGE, invalid, StatusCode::BAD_REQUEST)
            .await;
    }
    for invalid in [
        json!({}),
        json!([item]),
        json!({"ItemId":"bad"}),
        json!({"ItemId":item,"Confirmed":true}),
    ] {
        library
            .request(&confirm, invalid, StatusCode::BAD_REQUEST)
            .await;
    }
    library
        .request(
            "/Admin/Files/bad/Confirm",
            json!({"ItemId":item}),
            StatusCode::BAD_REQUEST,
        )
        .await;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM edition_files")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    let page = library
        .request(PAGE, json!({"Limit":100}), StatusCode::OK)
        .await;
    assert_eq!(page["Items"][0]["ItemId"], json!(item));
    assert_eq!(page["Items"][0]["Evidence"], "TitleYear");
    sessions::logout(&pool, &library.admin.token, None)
        .await
        .unwrap();
    library
        .request(PAGE, json!({}), StatusCode::UNAUTHORIZED)
        .await;
    library
        .request(&confirm, json!({"ItemId":item}), StatusCode::UNAUTHORIZED)
        .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn cursor_reaches_every_file_without_disclosing_sidecar_data_or_host_paths(pool: PgPool) {
    let library = Library::new(&pool, &["Gone.mkv", "Bad.mkv"]).await;
    fs::remove_file(library.dir.path().join("Gone.mkv")).unwrap();
    fs::write(
        library.dir.path().join("Bad.nfo"),
        "<movie>private contents",
    )
    .unwrap();
    let files: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id,relative_path FROM media_files ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(files.len(), 2);
    let mut request = json!({"Limit":1});
    for (index, (id, name)) in files.iter().enumerate() {
        let page = library.request(PAGE, request, StatusCode::OK).await;
        let item = match name.as_str() {
            "Gone.mkv" => {
                json!({"FileId":id,"LibraryId":library.id,"RelativePath":name,"Status":"Failed"})
            }
            "Bad.mkv" => json!({
                "FileId":id,"LibraryId":library.id,"RelativePath":name,
                "Status":"Review","Reason":"Missing","Hints":[],"Incomplete":true,
                "SidecarError":"invalid NFO document"
            }),
            _ => panic!("unexpected scanned file"),
        };
        assert_eq!(
            page,
            json!({"Items":[item],"Next":(index==0).then_some(id)})
        );
        request = json!({"After":page["Next"],"Limit":1});
    }
    // Closing just this test's application pool simulates a database outage.
    pool.close().await;
    library
        .request(PAGE, json!({}), StatusCode::SERVICE_UNAVAILABLE)
        .await;
}
