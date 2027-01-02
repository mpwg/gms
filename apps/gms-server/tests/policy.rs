// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local policy checks for #3, #92, #93 and #102. Jellyfin OpenAPI 12.4.0
//! UpdateUserPolicy: https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json.
//! The reference accepted a restricted folder list with 204.
//! Downloading starts enabled as observed for a regular reference user.
//! Jellyfin 12.4.0 defaults SyncPlayAccess to CreateAndJoinGroups and
//! lists JoinGroups and None as the other SyncPlayUserAccessType values.
//! GMS starts video transcoding disabled and stores the account preference
//! independently of the server's restrictions.

#[path = "policy/directory.rs"]
mod directory;
#[path = "policy/providers.rs"]
mod providers;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use gms_store::{
    accounts,
    sessions::{self, Device, Login},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

async fn request(
    app: &Router,
    actor: Option<&Login>,
    method: &str,
    path: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> Value {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(login) = actor {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{}""#, login.token),
        );
    }
    let body = if let Some(data) = body {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(data.to_string())
    } else {
        Body::empty()
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "{method} {path}");
    if matches!(
        expected,
        StatusCode::BAD_REQUEST | StatusCode::UNSUPPORTED_MEDIA_TYPE
    ) {
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next());
        assert_eq!(content_type, Some("application/json"));
    }
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    if expected == StatusCode::FORBIDDEN {
        assert!(
            bytes.is_empty(),
            "expected an empty 403 for {method} {path}"
        );
    }
    if bytes.is_empty() {
        assert_ne!(expected, StatusCode::OK);
        Value::Null
    } else {
        assert_ne!(expected, StatusCode::NO_CONTENT);
        let data: Value = serde_json::from_slice(&bytes).unwrap();
        if matches!(
            expected,
            StatusCode::BAD_REQUEST | StatusCode::UNSUPPORTED_MEDIA_TYPE
        ) {
            assert_eq!(data["status"], expected.as_u16());
            assert!(data["title"].is_string());
        }
        data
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

async fn library(pool: &PgPool, kind: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO libraries(kind,name) VALUES ($1,$1) RETURNING id")
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap()
}

struct Fixture {
    app: Router,
    admin: Login,
    a: Login,
    b: Login,
    movies: Uuid,
    shows: Uuid,
}

impl Fixture {
    async fn new(pool: &PgPool) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let owner = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let movies = library(pool, "movies").await;
        let shows = library(pool, "shows").await;
        for (name, grant) in [("Alex", movies), ("Lee", shows)] {
            let user = accounts::create_user(pool, owner, name, "fixture".into())
                .await
                .unwrap();
            accounts::set_grant(pool, owner, user, grant, true)
                .await
                .unwrap();
        }
        Self {
            app,
            admin: login(pool, "Robin", "A").await,
            a: login(pool, "Alex", "A").await,
            b: login(pool, "Lee", "B").await,
            movies,
            shows,
        }
    }

    async fn change(&self, actor: &Login, target: Uuid, policy: Value, expected: StatusCode) {
        let path = format!("/Users/{}/Policy", target.simple());
        request(
            &self.app,
            Some(actor),
            "POST",
            &path,
            Some(policy),
            expected,
        )
        .await;
    }

    async fn profile(&self, actor: &Login) -> Value {
        request(
            &self.app,
            Some(actor),
            "GET",
            "/Users/Me",
            None,
            StatusCode::OK,
        )
        .await
    }

    async fn check_library(&self, actor: &Login, grant: Uuid) {
        let profile = self.profile(actor).await;
        assert_eq!(profile["Policy"]["IsAdministrator"], false);
        assert_eq!(profile["Policy"]["EnableAllFolders"], false);
        assert_eq!(
            profile["Policy"]["EnabledFolders"],
            json!([grant.simple().to_string()])
        );
        let views = request(
            &self.app,
            Some(actor),
            "GET",
            "/UserViews",
            None,
            StatusCode::OK,
        )
        .await;
        assert_eq!(views["TotalRecordCount"], 1);
        assert_eq!(views["Items"][0]["Id"], grant.simple().to_string());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn regular_user_cannot_promote_self_and_a_revoked_session_cannot_read_its_profile(
    pool: PgPool,
) {
    let f = Fixture::new(&pool).await;
    f.change(
        &f.a,
        f.a.session.user_id,
        json!({"IsAdministrator":true,"EnableAllFolders":true}),
        StatusCode::FORBIDDEN,
    )
    .await;
    f.check_library(&f.a, f.movies).await;
    sessions::revoke(&pool, f.admin.session.user_id, f.a.session.id)
        .await
        .unwrap();
    request(
        &f.app,
        Some(&f.a),
        "GET",
        "/Users/Me",
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn administrator_replaces_only_the_named_users_grants(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let other_movies = library(&pool, "movies").await;
    f.check_library(&f.a, f.movies).await;
    f.check_library(&f.b, f.shows).await;
    f.change(
        &f.admin,
        f.a.session.user_id,
        json!({
            "EnableAllFolders":false,"EnabledFolders":[other_movies.simple().to_string()]
        }),
        StatusCode::NO_CONTENT,
    )
    .await;
    f.check_library(&f.a, other_movies).await;
    f.check_library(&f.b, f.shows).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ordinary_user_cannot_modify_a_second_account_even_after_relogin(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    f.change(
        &f.a,
        f.b.session.user_id,
        json!({"EnabledFolders":[f.shows,f.movies]}),
        StatusCode::FORBIDDEN,
    )
    .await;
    f.check_library(&f.b, f.shows).await;
    f.check_library(&login(&pool, "Lee", "C").await, f.shows)
        .await;
    f.check_library(&login(&pool, "Alex", "D").await, f.movies)
        .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn playback_permissions_persist_independently_for_one_account(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let target = f.a.session.user_id;
    f.change(
        &f.admin,
        target,
        json!({"EnableContentDownloading":false}),
        StatusCode::NO_CONTENT,
    )
    .await;
    let restricted = f.profile(&f.a).await;
    assert_eq!(restricted["Policy"]["EnableContentDownloading"], false);
    assert_eq!(
        restricted["Policy"]["EnableVideoPlaybackTranscoding"],
        false
    );

    f.change(
        &f.a,
        target,
        json!({"EnableContentDownloading":true,"EnableVideoPlaybackTranscoding":true}),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(f.profile(&f.a).await["Policy"], restricted["Policy"]);
    f.change(
        &f.admin,
        target,
        json!({"enableVideoPlaybackTranscoding":true}),
        StatusCode::NO_CONTENT,
    )
    .await;
    f.change(
        &f.admin,
        target,
        json!({"IsDisabled":false}),
        StatusCode::NO_CONTENT,
    )
    .await;
    let changed = f.profile(&login(&pool, "Alex", "Tablet").await).await;
    assert_eq!(changed["Policy"]["EnableContentDownloading"], false);
    assert_eq!(changed["Policy"]["EnableVideoPlaybackTranscoding"], true);
    f.check_library(&f.a, f.movies).await;
    let other = f.profile(&f.b).await;
    assert_eq!(other["Policy"]["EnableContentDownloading"], true);
    assert_eq!(other["Policy"]["EnableVideoPlaybackTranscoding"], false);

    f.change(
        &f.admin,
        target,
        json!({"enableContentDownloading":true,"EnableVideoPlaybackTranscoding":false}),
        StatusCode::NO_CONTENT,
    )
    .await;
    let restored = f.profile(&f.a).await;
    assert_eq!(restored["Policy"]["EnableContentDownloading"], true);
    assert_eq!(restored["Policy"]["EnableVideoPlaybackTranscoding"], false);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn sync_play_access_is_current_in_profiles_the_directory_and_login(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let target = f.a.session.user_id;
    let created = request(
        &f.app,
        Some(&f.admin),
        "POST",
        "/Users/New",
        Some(json!({"Name":"Dana"})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(created["Policy"]["SyncPlayAccess"], "CreateAndJoinGroups");
    let mut expected = f.profile(&f.a).await["Policy"].clone();
    assert_eq!(expected["SyncPlayAccess"], "CreateAndJoinGroups");
    for (field, level) in [
        ("SyncPlayAccess", "JoinGroups"),
        ("SyncPlayAccess", "CreateAndJoinGroups"),
        ("syncPlayAccess", "None"),
    ] {
        f.change(
            &f.admin,
            target,
            json!({(field): level}),
            StatusCode::NO_CONTENT,
        )
        .await;
        expected["SyncPlayAccess"] = json!(level);
        assert_eq!(f.profile(&f.a).await["Policy"], expected);
        let users = request(
            &f.app,
            Some(&f.admin),
            "GET",
            "/Users",
            None,
            StatusCode::OK,
        )
        .await;
        assert_eq!(users[0]["Name"], "Alex");
        assert_eq!(users[0]["Policy"], expected);
        assert_eq!(
            f.profile(&f.b).await["Policy"]["SyncPlayAccess"],
            "CreateAndJoinGroups"
        );
    }

    f.change(
        &f.admin,
        target,
        json!({"EnableContentDownloading":false}),
        StatusCode::NO_CONTENT,
    )
    .await;
    let sign_in = Request::post("/Users/AuthenticateByName")
        .header(
            header::AUTHORIZATION,
            r#"MediaBrowser DeviceId="tablet", Device="Screen""#,
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"Username":"Alex","Pw":"fixture"}"#))
        .unwrap();
    let response = f.app.clone().oneshot(sign_in).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let login: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(login["User"]["Policy"]["SyncPlayAccess"], "None");
    assert_eq!(login["User"]["Policy"]["EnableContentDownloading"], false);
    f.check_library(&f.a, f.movies).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_or_unauthorized_policy_changes_cannot_relax_sync_play_restrictions(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let target = f.a.session.user_id;
    f.change(
        &f.admin,
        target,
        json!({"SyncPlayAccess":"None"}),
        StatusCode::NO_CONTENT,
    )
    .await;
    f.change(
        &f.a,
        target,
        json!({"SyncPlayAccess":"CreateAndJoinGroups"}),
        StatusCode::FORBIDDEN,
    )
    .await;
    for value in [
        json!("Unknown"),
        json!(null),
        json!(1),
        json!({"JoinGroups":null}),
    ] {
        f.change(
            &f.admin,
            target,
            json!({"SyncPlayAccess":value, "IsAdministrator":true}),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    assert_eq!(f.profile(&f.a).await["Policy"]["SyncPlayAccess"], "None");
    f.check_library(&f.a, f.movies).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn unknown_library_rolls_back_role_disable_grants_and_session_revocation(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    for all in [false, true] {
        f.change(
            &f.admin,
            f.a.session.user_id,
            json!({
                "IsAdministrator":true, "IsDisabled":true, "SyncPlayAccess":"None",
                "EnableContentDownloading":false, "EnableVideoPlaybackTranscoding":true,
                "EnableAllFolders":all, "EnabledFolders":[f.shows, Uuid::nil()]
            }),
            StatusCode::BAD_REQUEST,
        )
        .await;
        f.check_library(&f.a, f.movies).await;
        let unchanged = f.profile(&f.a).await;
        assert_eq!(unchanged["Policy"]["SyncPlayAccess"], "CreateAndJoinGroups");
        assert_eq!(unchanged["Policy"]["EnableContentDownloading"], true);
        assert_eq!(unchanged["Policy"]["EnableVideoPlaybackTranscoding"], false);
    }
    f.check_library(&f.b, f.shows).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn disabling_an_account_permanently_revokes_all_its_existing_sessions(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let second = login(&pool, "Alex", "Tablet").await;
    let target = f.a.session.user_id;
    f.change(
        &f.admin,
        target,
        json!({"IsDisabled":true}),
        StatusCode::NO_CONTENT,
    )
    .await;
    request(
        &f.app,
        Some(&f.a),
        "GET",
        "/Users/Me",
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    f.change(
        &f.admin,
        target,
        json!({"isDisabled":false}),
        StatusCode::NO_CONTENT,
    )
    .await;
    for session in [&second, &f.a] {
        request(
            &f.app,
            Some(session),
            "GET",
            "/Users/Me",
            None,
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
    f.check_library(&login(&pool, "Alex", "New").await, f.movies)
        .await;
    f.check_library(&f.b, f.shows).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn promotion_is_explicit_and_administrators_cannot_lock_themselves_out(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    for payload in [json!({"IsDisabled":true}), json!({"IsAdministrator":false})] {
        f.change(
            &f.admin,
            f.admin.session.user_id,
            payload,
            StatusCode::FORBIDDEN,
        )
        .await;
        assert_eq!(f.profile(&f.admin).await["Policy"]["IsAdministrator"], true);
    }
    f.change(
        &f.admin,
        f.a.session.user_id,
        json!({"isAdministrator":true}),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(f.profile(&f.a).await["Policy"]["IsAdministrator"], true);
    f.change(
        &f.admin,
        f.a.session.user_id,
        json!({"IsAdministrator":false}),
        StatusCode::NO_CONTENT,
    )
    .await;
    f.check_library(&f.a, f.movies).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn all_folders_grants_a_snapshot_without_granting_future_libraries(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let target = f.a.session.user_id;
    f.change(
        &f.admin,
        target,
        json!({"enableAllFolders":true}),
        StatusCode::NO_CONTENT,
    )
    .await;
    let future = library(&pool, "shows").await;
    let profile = f.profile(&f.a).await;
    assert_eq!(profile["Policy"]["IsAdministrator"], false);
    assert_eq!(profile["Policy"]["EnableAllFolders"], false);
    assert_eq!(
        profile["Policy"]["EnabledFolders"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(accounts::can_read(&pool, target, f.movies).await.unwrap());
    assert!(accounts::can_read(&pool, target, f.shows).await.unwrap());
    assert!(!accounts::can_read(&pool, target, future).await.unwrap());
    f.change(
        &f.admin,
        target,
        json!({"EnableAllFolders":false}),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(f.profile(&f.a).await["Policy"]["EnabledFolders"], json!([]));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn policy_requires_auth_a_known_user_and_a_valid_body(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let path = format!("/Users/{}/Policy", f.a.session.user_id);
    request(
        &f.app,
        Some(&f.a),
        "POST",
        &path,
        None,
        StatusCode::FORBIDDEN,
    )
    .await;
    request(
        &f.app,
        None,
        "POST",
        &path,
        Some(json!({"IsAdministrator":true})),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let media_error = request(
        &f.app,
        Some(&f.admin),
        "POST",
        &path,
        None,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
    )
    .await;
    assert_eq!(media_error["title"], "Unsupported Media Type");
    let missing = request(
        &f.app,
        Some(&f.admin),
        "POST",
        &path,
        Some(Value::Null),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        missing["errors"],
        json!({
            "": ["A non-empty request body is required."],
            "newPolicy": ["The newPolicy field is required."]
        })
    );
    let id_error = request(
        &f.app,
        Some(&f.admin),
        "POST",
        "/Users/wrong/Policy",
        Some(json!({"IsDisabled":true})),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        id_error["errors"],
        json!({"userId":["The value 'wrong' is not valid."]})
    );
    let missing = request(
        &f.app,
        Some(&f.admin),
        "POST",
        &format!("/Users/{}/Policy", Uuid::from_u128(47)),
        Some(json!({"IsDisabled":true})),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(
        missing,
        json!({
            "type":"https://tools.ietf.org/html/rfc9110#section-15.5.5",
            "status":404, "title":"Not Found"
        })
    );
    let invalid_flag = request(
        &f.app,
        Some(&f.admin),
        "POST",
        &path,
        Some(json!({"IsAdministrator":"bad"})),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(invalid_flag["errors"]["$.IsAdministrator"].is_array());
    assert!(invalid_flag["errors"]["newPolicy"].is_array());
    for body in [
        Some(json!({})),
        Some(json!({"IsAdministrator":"true"})),
        Some(json!({"EnableContentDownloading":false,"EnableVideoPlaybackTranscoding":"yes"})),
        Some(json!({"enableContentDownloading":true,"EnableContentDownloading":false})),
        Some(json!({"EnableAllFolders":true,"BlockedMediaFolders":[f.movies]})),
        Some(json!({"EnabledFolders":["not-an-id"]})),
        Some(json!({"IsDisabled":true,"AuthenticationProviderId":"Unknown"})),
    ] {
        request(
            &f.app,
            Some(&f.admin),
            "POST",
            &path,
            body,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    f.change(
        &f.admin,
        Uuid::nil(),
        json!({"IsDisabled":true}),
        StatusCode::NOT_FOUND,
    )
    .await;
    let own = f.profile(&f.a).await;
    f.change(
        &f.admin,
        f.a.session.user_id,
        own["Policy"].clone(),
        StatusCode::NO_CONTENT,
    )
    .await;
    f.check_library(&f.a, f.movies).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn policy_fields_require_names(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let policy = f.profile(&f.a).await["Policy"].clone();
    f.change(
        &f.admin,
        f.a.session.user_id,
        json!([true, null, null, null, null, null, null, null, null, null]),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(f.profile(&f.a).await["Policy"], policy);
}
