// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local HTTP contracts for #43, based on the Jellyfin OpenAPI 12.4.0
//! PlaybackStartInfo, PlaybackProgressInfo, PlaybackStopInfo and UserItemDataDto
//! schemas and GetResumeItems at https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json.
//! The ordering guarantees are GMS requirements, not reference observations.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use gms_store::{
    accounts,
    catalog::{self, Item},
    progress::reserve,
    sessions::{self, Device, Login},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const START: &str = "/Sessions/Playing";
const PROGRESS: &str = "/Sessions/Playing/Progress";
const STOP: &str = "/Sessions/Playing/Stopped";
const PING: &str = "/Sessions/Playing/Ping";
const RESUME: &str = "/UserItems/Resume";
const MINUTE: i64 = 600_000_000;

async fn send(app: &Router, login: Option<&Login>, path: &str, body: Option<String>) -> Response {
    let mut request = if path.starts_with(RESUME) {
        Request::get(path)
    } else {
        Request::post(path)
    };
    if let Some(login) = login {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{}""#, login.token),
        );
    }
    let body = if let Some(body) = body {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(body)
    } else {
        Body::empty()
    };
    app.clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap()
}

async fn request(
    app: &Router,
    login: Option<&Login>,
    path: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> Value {
    let response = send(app, login, path, body.map(|value| value.to_string())).await;
    assert_eq!(response.status(), expected, "{path}");
    if expected == StatusCode::OK {
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
    }
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    if expected == StatusCode::OK {
        serde_json::from_slice(&bytes).unwrap()
    } else {
        assert!(bytes.is_empty(), "unexpected body for {path}");
        Value::Null
    }
}

async fn login(pool: &PgPool, name: &str, device_id: &str) -> Login {
    sessions::authenticate(
        pool,
        name,
        "fixture".into(),
        Device {
            id: device_id,
            name: "Screen",
        },
    )
    .await
    .unwrap()
}

struct Fixture {
    app: Router,
    viewer: Login,
    admin: Uuid,
    library: Uuid,
    item: Uuid,
    edition: Uuid,
    file: Uuid,
}

impl Fixture {
    async fn new(pool: &PgPool) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let reader = accounts::create_user(pool, admin, "Alex", "fixture".into())
            .await
            .unwrap();
        let viewer = login(pool, "Alex", "A").await;
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(kind,name) VALUES ('shows','Library') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        accounts::set_grant(pool, admin, reader, library, true)
            .await
            .unwrap();
        let mut db = pool.acquire().await.unwrap();
        let root = catalog::register_root(&mut db, library, "/fixture")
            .await
            .unwrap();
        let series_id = catalog::create_item(&mut db, library, Item::Series, "Harbor")
            .await
            .unwrap();
        let season_id = catalog::create_item(
            &mut db,
            library,
            Item::Season {
                series_id,
                number: 1,
            },
            "Season 1",
        )
        .await
        .unwrap();
        let item = catalog::create_item(
            &mut db,
            library,
            Item::Episode {
                season_id,
                number: 3,
            },
            "Dock",
        )
        .await
        .unwrap();
        let edition = catalog::edition(&mut db, item, "Broadcast").await.unwrap();
        let file = Uuid::new_v4();
        catalog::save_file(&mut db, library, root, file, "Harbor/S01E03.mkv")
            .await
            .unwrap();
        catalog::link_file(&mut db, edition, file).await.unwrap();
        Self {
            app,
            viewer,
            admin,
            library,
            item,
            edition,
            file,
        }
    }

    fn body(&self, play: Uuid, ticks: Option<i64>) -> Value {
        json!({
            "PlaySessionId": play.simple().to_string(),
            "ItemId": self.item.simple().to_string(),
            "MediaSourceId": self.file.simple().to_string(),
            "PositionTicks": ticks,
        })
    }

    async fn reserve(&self, pool: &PgPool) -> Uuid {
        let session = &self.viewer.session;
        reserve(pool, session.user_id, session.id, self.item)
            .await
            .unwrap()
    }

    async fn report(&self, path: &str, play: Uuid, ticks: Option<i64>) {
        request(
            &self.app,
            Some(&self.viewer),
            path,
            Some(self.body(play, ticks)),
            StatusCode::NO_CONTENT,
        )
        .await;
    }

    async fn check_resume(&self, app: &Router, viewer: &Login, ticks: i64) {
        let list = request(app, Some(viewer), RESUME, None, StatusCode::OK).await;
        assert_eq!(list["TotalRecordCount"], 1);
        assert_eq!(list["Items"].as_array().unwrap().len(), 1);
        let row = &list["Items"][0];
        assert_eq!(row["Id"], self.item.simple().to_string());
        assert_eq!(row["Type"], "Episode");
        assert_eq!(row["Name"], "Dock");
        assert_eq!(row["UserData"]["Key"], self.edition.simple().to_string());
        assert_eq!(row["UserData"]["PlaybackPositionTicks"], ticks);
        assert_eq!(row["MediaSources"][0]["Id"], self.file.simple().to_string());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn late_progress_and_repeated_stop_preserve_the_confirmed_eighteen_minutes(pool: PgPool) {
    let fixture = Fixture::new(&pool).await;
    let play = fixture.reserve(&pool).await;
    fixture.report(START, play, None).await;
    fixture.report(STOP, play, Some(18 * MINUTE)).await;
    fixture.report(PROGRESS, play, Some(22 * MINUTE)).await;
    fixture.report(STOP, play, Some(18 * MINUTE)).await;
    fixture
        .check_resume(&fixture.app, &fixture.viewer, 18 * MINUTE)
        .await;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM playback_sessions WHERE state='stopped'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn active_rewind_survives_a_stop_without_ticks_and_a_restart(pool: PgPool) {
    let fixture = Fixture::new(&pool).await;
    let play = fixture.reserve(&pool).await;
    fixture.report(START, play, Some(24 * MINUTE)).await;
    let ping = format!("/Sessions/Playing/Ping?playSessionId={}", play.simple());
    request(
        &fixture.app,
        Some(&fixture.viewer),
        &ping,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let rewind = json!({
        "itemId": fixture.item,
        "mediaSourceId": fixture.file,
        "playSessionId": play,
        "positionTicks": 14 * MINUTE,
    });
    request(
        &fixture.app,
        Some(&fixture.viewer),
        PROGRESS,
        Some(rewind),
        StatusCode::NO_CONTENT,
    )
    .await;
    fixture.report(STOP, play, None).await;
    let restarted = gms_server::router(pool).await.unwrap();
    fixture
        .check_resume(&restarted, &fixture.viewer, 14 * MINUTE)
        .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn newest_playback_of_the_edition_wins_over_a_late_stop(pool: PgPool) {
    let fixture = Fixture::new(&pool).await;
    let old = fixture.reserve(&pool).await;
    fixture.report(START, old, None).await;
    let new = fixture.reserve(&pool).await;
    fixture.report(START, new, None).await;
    fixture.report(PROGRESS, new, Some(16 * MINUTE)).await;
    fixture.report(STOP, old, Some(30 * MINUTE)).await;
    fixture
        .check_resume(&fixture.app, &fixture.viewer, 16 * MINUTE)
        .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn second_device_reads_a_confirmed_stop_immediately_and_after_restart(pool: PgPool) {
    let fixture = Fixture::new(&pool).await;
    let other = login(&pool, "Alex", "B").await;
    let play = fixture.reserve(&pool).await;
    fixture.report(START, play, None).await;
    let ticks = 19_300_000_000;
    let start = std::time::Instant::now();
    fixture.report(STOP, play, Some(ticks)).await;
    let elapsed = start.elapsed();
    fixture.check_resume(&fixture.app, &other, ticks).await;
    let restarted = gms_server::router(pool).await.unwrap();
    fixture.check_resume(&restarted, &other, ticks).await;
    eprintln!(
        "Confirmed HTTP stop at 32:10 in {elapsed:?}, visible from the second device before and after router restart"
    );
}

async fn validation_errors(response: Response, path: &str) -> Value {
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json; charset=utf-8"),
        "{path}"
    );
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let mut problem: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        problem["type"],
        "https://tools.ietf.org/html/rfc9110#section-15.5.1"
    );
    assert_eq!(problem["title"], "One or more validation errors occurred.");
    assert_eq!(problem["status"], 400);
    problem["errors"].take()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn missing_playback_inputs_require_auth_and_preserve_the_active_session(pool: PgPool) {
    let fixture = Fixture::new(&pool).await;
    let play = fixture.reserve(&pool).await;
    fixture.report(START, play, Some(MINUTE)).await;

    // Unmodified Jellyfin 12.4.0 returns field errors for authenticated
    // empty POSTs. Only missing request bodies also have an empty key.
    for (path, field) in [
        (START, "playbackStartInfo"),
        (PROGRESS, "playbackProgressInfo"),
        (STOP, "playbackStopInfo"),
        (PING, "playSessionId"),
    ] {
        request(&fixture.app, None, path, None, StatusCode::UNAUTHORIZED).await;
        let response = send(&fixture.app, Some(&fixture.viewer), path, None).await;
        let errors = validation_errors(response, path).await;
        assert_eq!(
            errors[field],
            json!([format!("The {field} field is required.")])
        );
        if path == PING {
            assert!(errors.get("").is_none());
        } else {
            assert_eq!(errors[""], json!(["A non-empty request body is required."]));
            let typed = send(
                &fixture.app,
                Some(&fixture.viewer),
                path,
                Some(String::new()),
            )
            .await;
            assert_eq!(validation_errors(typed, path).await, errors);
        }
        fixture
            .check_resume(&fixture.app, &fixture.viewer, MINUTE)
            .await;
    }

    fixture.report(PROGRESS, play, Some(2 * MINUTE)).await;
    fixture.report(STOP, play, None).await;
    fixture
        .check_resume(&fixture.app, &fixture.viewer, 2 * MINUTE)
        .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn progress_endpoints_reject_missing_auth_invalid_input_and_spoofed_identity(pool: PgPool) {
    let fixture = Fixture::new(&pool).await;
    let app = &fixture.app;
    let play = fixture.reserve(&pool).await;
    let viewer = Some(&fixture.viewer);
    let valid = fixture.body(play, Some(MINUTE));
    for path in [START, PROGRESS, STOP] {
        request(
            app,
            None,
            path,
            Some(valid.clone()),
            StatusCode::UNAUTHORIZED,
        )
        .await;
        for body in [json!({}), fixture.body(play, Some(-1))] {
            request(app, viewer, path, Some(body), StatusCode::BAD_REQUEST).await;
        }
        let malformed = send(app, viewer, path, Some("{".into())).await;
        assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
        assert!(
            to_bytes(malformed.into_body(), 4096)
                .await
                .unwrap()
                .is_empty()
        );
        let mut spoof = valid.clone();
        spoof["UserId"] = json!(fixture.admin);
        request(app, viewer, path, Some(spoof), StatusCode::FORBIDDEN).await;
        let mut wrong = valid.clone();
        wrong["SessionId"] = json!(Uuid::nil());
        request(app, viewer, path, Some(wrong), StatusCode::FORBIDDEN).await;
    }
    request(
        app,
        viewer,
        PROGRESS,
        Some(fixture.body(play, None)),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let ping = format!("/Sessions/Playing/Ping?PlaySessionId={play}");
    for path in [RESUME, &ping, "/UserItems/Resume?imageTypeLimit=-1"] {
        request(app, None, path, None, StatusCode::UNAUTHORIZED).await;
    }
    for path in [
        "/UserItems/Resume?StartIndex=-1",
        "/UserItems/Resume?userId=bad",
        "/UserItems/Resume?enableImages=bad",
        "/UserItems/Resume?EnableUserData=bad",
        "/Sessions/Playing/Ping?playSessionId=bad",
    ] {
        request(app, viewer, path, None, StatusCode::BAD_REQUEST).await;
    }
    for path in [
        format!("{RESUME}?UserId={}", fixture.admin),
        format!(
            "{RESUME}?userId={}&enableUserData=false&enableImages=false",
            fixture.admin
        ),
        format!("{ping}&userId={}", fixture.admin),
    ] {
        request(app, viewer, &path, None, StatusCode::FORBIDDEN).await;
    }
    let empty = request(app, viewer, RESUME, None, StatusCode::OK).await;
    assert_eq!(empty["TotalRecordCount"], 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn revoked_access_and_foreign_sessions_cannot_change_a_position(pool: PgPool) {
    let fixture = Fixture::new(&pool).await;
    let play = fixture.reserve(&pool).await;
    let other = login(&pool, "Robin", "B").await;
    let ping = format!("/Sessions/Playing/Ping?playSessionId={play}");
    fixture.report(START, play, None).await;
    fixture.report(PROGRESS, play, Some(MINUTE)).await;
    for path in [START, PROGRESS, STOP] {
        request(
            &fixture.app,
            Some(&other),
            path,
            Some(fixture.body(play, Some(2 * MINUTE))),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    request(
        &fixture.app,
        Some(&other),
        &ping,
        None,
        StatusCode::FORBIDDEN,
    )
    .await;
    let list = request(&fixture.app, Some(&other), RESUME, None, StatusCode::OK).await;
    assert_eq!(list["TotalRecordCount"], 0);
    fixture
        .check_resume(&fixture.app, &fixture.viewer, MINUTE)
        .await;
    accounts::set_grant(
        &pool,
        fixture.admin,
        fixture.viewer.session.user_id,
        fixture.library,
        false,
    )
    .await
    .unwrap();
    let viewer = Some(&fixture.viewer);
    request(
        &fixture.app,
        viewer,
        STOP,
        Some(fixture.body(play, Some(3 * MINUTE))),
        StatusCode::FORBIDDEN,
    )
    .await;
    request(&fixture.app, viewer, &ping, None, StatusCode::FORBIDDEN).await;
    let list = request(&fixture.app, viewer, RESUME, None, StatusCode::OK).await;
    assert_eq!(list["TotalRecordCount"], 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn resume_numbers_are_checked_after_auth_and_report_the_decoded_value(pool: PgPool) {
    let fixture = Fixture::new(&pool).await;
    let app = &fixture.app;
    let viewer = Some(&fixture.viewer);
    let play = fixture.reserve(&pool).await;
    fixture.report(START, play, Some(MINUTE)).await;

    // Unmodified Jellyfin 12.4.0 reports the rejected limit or startIndex.
    // GMS checks imageTypeLimit using the same Int32 contract.
    for (query, field, value) in [
        ("limit=invalid", "limit", "invalid"),
        ("Limit=2147483648", "limit", "2147483648"),
        ("startIndex=wrong", "startIndex", "wrong"),
        ("StartIndex=4294967296", "startIndex", "4294967296"),
        (
            "imageTypeLimit=bad%2Qnumber",
            "imageTypeLimit",
            "bad%2Qnumber",
        ),
        ("ImageTypeLimit=a%26b+c", "imageTypeLimit", "a&b c"),
    ] {
        let path = format!("{RESUME}?{query}");
        request(app, None, &path, None, StatusCode::UNAUTHORIZED).await;
        let response = send(app, viewer, &path, None).await;
        assert_eq!(
            validation_errors(response, &path).await,
            json!({ (field): [format!("The value '{value}' is not valid.")] }),
            "{path}"
        );
    }

    let path = format!("{RESUME}?limit=2&startIndex=bad&imageTypeLimit=2147483648");
    let response = send(app, viewer, &path, None).await;
    assert_eq!(
        validation_errors(response, &path).await,
        json!({
            "startIndex": ["The value 'bad' is not valid."],
            "imageTypeLimit": ["The value '2147483648' is not valid."]
        })
    );

    for (query, start) in [
        ("limit=0&StartIndex=0&ImageTypeLimit=0", 0),
        (
            "Limit=2147483647&startIndex=2147483647&imageTypeLimit=2147483647",
            2147483647,
        ),
    ] {
        let path = format!("{RESUME}?{query}");
        let page = request(app, viewer, &path, None, StatusCode::OK).await;
        assert_eq!(
            page,
            json!({"TotalRecordCount":1,"Items":[],"StartIndex":start})
        );
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn resume_filters_and_pages_the_distinct_editions_of_one_item(pool: PgPool) {
    let mut fixture = Fixture::new(&pool).await;
    let broadcast = fixture.reserve(&pool).await;
    fixture.report(START, broadcast, None).await;
    fixture.report(STOP, broadcast, Some(MINUTE)).await;
    let first = fixture.edition;
    let first_file = fixture.file;
    let mut db = pool.acquire().await.unwrap();
    let root = catalog::register_root(&mut db, fixture.library, "/fixture")
        .await
        .unwrap();
    let alternate = catalog::edition(&mut db, fixture.item, "Extended")
        .await
        .unwrap();
    fixture.file = Uuid::new_v4();
    catalog::save_file(
        &mut db,
        fixture.library,
        root,
        fixture.file,
        "Harbor/Extended.mkv",
    )
    .await
    .unwrap();
    catalog::link_file(&mut db, alternate, fixture.file)
        .await
        .unwrap();
    drop(db);
    let play = fixture.reserve(&pool).await;
    fixture.report(START, play, None).await;
    fixture.report(STOP, play, Some(2 * MINUTE)).await;

    let viewer = Some(&fixture.viewer);
    let page = format!(
        "{RESUME}?searchTerm=Dock&parentId={}&startIndex=1&Limit=1",
        fixture.library
    );
    let older = request(&fixture.app, viewer, &page, None, StatusCode::OK).await;
    assert_eq!(older["TotalRecordCount"], 2);
    assert_eq!(older["StartIndex"], 1);
    assert_eq!(older["Items"].as_array().unwrap().len(), 1);
    assert_eq!(
        older["Items"][0]["UserData"]["Key"],
        first.simple().to_string()
    );
    let latest = request(&fixture.app, viewer, RESUME, None, StatusCode::OK).await;
    assert_eq!(
        latest["Items"][0]["UserData"]["Key"],
        alternate.simple().to_string()
    );
    assert_eq!(
        latest["Items"][0]["UserData"]["PlaybackPositionTicks"],
        2 * MINUTE
    );
    assert_eq!(
        latest["Items"][1]["UserData"]["PlaybackPositionTicks"],
        MINUTE
    );
    let hidden = request(
        &fixture.app,
        viewer,
        &format!("{RESUME}?enableUserData=false"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(hidden["TotalRecordCount"], 2);
    assert_eq!(hidden["Items"].as_array().unwrap().len(), 2);
    for (index, file) in [fixture.file, first_file].into_iter().enumerate() {
        let item = &hidden["Items"][index];
        assert!(item.get("UserData").is_none());
        assert_eq!(item["MediaSources"][0]["Id"], file.simple().to_string());
    }
    let restored = request(
        &fixture.app,
        viewer,
        &format!("{RESUME}?EnableUserData=true"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(restored, latest);
    for query in [
        "SearchTerm=Unrelated",
        "ParentId=00000000000000000000000000000000",
    ] {
        let path = format!("{RESUME}?{query}");
        let filtered = request(&fixture.app, viewer, &path, None, StatusCode::OK).await;
        assert_eq!(filtered["TotalRecordCount"], 0);
        assert!(filtered["Items"].as_array().unwrap().is_empty());
    }
}
