// SPDX-License-Identifier: AGPL-3.0-or-later

//! #92. GET /Items/{itemId}/Download and /File on unmodified Jellyfin 12.4.0.
//! A regular user received the original MP4 and a byte range of the MKV.
//! Only Download suggested an attachment name. Credential scope and grant
//! revocation below are local GMS privacy checks.

use super::{
    Body, EPISODE_FILE, HeaderMap, Library, PgPool, Request, ServiceExt, StatusCode, TempDir, Uuid,
    Value, accounts, add_episode, clips, header, interval, json, to_bytes,
};
use chrono::{DateTime, Utc};
use gms_store::api_keys;

async fn last_modified(dir: &TempDir, basename: &str) -> String {
    let metadata = tokio::fs::metadata(dir.path().join(basename))
        .await
        .unwrap();
    DateTime::<Utc>::from(metadata.modified().unwrap())
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

fn check_headers(headers: &HeaderMap, endpoint: &str, attachment: &str, modified: &str) {
    assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
    assert_eq!(headers[header::LAST_MODIFIED], modified);
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
    if endpoint == "Download" {
        assert_eq!(headers[header::CONTENT_DISPOSITION], attachment);
    } else {
        assert!(!headers.contains_key(header::CONTENT_DISPOSITION));
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn movie_bytes_are_unchanged_and_only_download_names_the_file(pool: PgPool) {
    let (movie, original) = interval(&pool).await;
    let modified = last_modified(&movie.dir, "Interval (2026).mp4").await;
    let attachment =
        r#"attachment; filename="Interval (2026).mp4"; filename*=UTF-8''Interval%20%282026%29.mp4"#;
    for endpoint in ["Download", "File"] {
        let path = format!("/Items/{}/{endpoint}", movie.item.simple());
        let (status, headers, body) = movie.read("GET", &path, None, None).await;
        assert_eq!(status, StatusCode::OK, "GET {path}");
        check_headers(&headers, endpoint, attachment, &modified);
        assert_eq!(headers[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(headers[header::CONTENT_LENGTH], original.len().to_string());
        assert!(body == original, "GET {path} changed the MP4");
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn episode_ranges_use_the_original_mkv_and_its_basename(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    let original = clips::blue_mkv();
    let (dir, episode, _) = add_episode(&pool, &c, &original).await;
    let modified = last_modified(&dir, EPISODE_FILE).await;
    let attachment =
        r#"attachment; filename="Wave - S01E01.mkv"; filename*=UTF-8''Wave%20-%20S01E01.mkv"#;
    for endpoint in ["File", "Download"] {
        let path = format!("/Items/{}/{endpoint}", episode.simple());
        let (status, headers, body) = c.read("GET", &path, Some("bytes=100-199"), None).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT, "GET {path}");
        check_headers(&headers, endpoint, attachment, &modified);
        assert_eq!(headers[header::CONTENT_TYPE], "video/x-matroska");
        assert_eq!(headers[header::CONTENT_LENGTH], "100");
        assert_eq!(
            headers[header::CONTENT_RANGE],
            format!("bytes 100-199/{}", original.len())
        );
        assert_eq!(body, &original[100..200], "GET {path}");
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn original_file_routes_authenticate_before_validating_item_id(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    for endpoint in ["Download", "File"] {
        let invalid = format!("/Items/wrong/{endpoint}");
        let path = format!("/Items/{}/{endpoint}", c.item.simple());
        for uri in [
            &invalid,
            &path,
            &format!("{path}?ApiKey={}&DeviceId=tablet", c.login.token),
            &format!("{path}?api_key={}", c.login.token),
        ] {
            let request = Request::get(uri).body(Body::empty()).unwrap();
            let response = c.app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{endpoint}");
            assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
        }
        let (status, _, body) = c.read("GET", &invalid, None, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "GET {invalid}");
        let problem: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            problem["errors"],
            json!({"itemId":["The value 'wrong' is not valid."]})
        );
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn access_to_the_library_inventory_does_not_grant_original_files(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    let master = std::sync::Arc::new(api_keys::MasterKey::new([47; 32]));
    api_keys::create(&pool, c.admin, &master, "Fixture")
        .await
        .unwrap();
    let keys = api_keys::list(&pool, c.admin, &master).await.unwrap();
    api_keys::set_catalog_libraries(&pool, c.admin, keys[0].id, &[c.library])
        .await
        .unwrap();
    let app = c.app.layer(axum::Extension(master));
    let get = async |path: &str| {
        let request = Request::get(path)
            .header(
                header::AUTHORIZATION,
                format!(r#"MediaBrowser Token="{}""#, keys[0].token),
            )
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap()
    };
    let inventory = get(&format!("/Items/Latest?ParentId={}", c.library)).await;
    assert_eq!(inventory.status(), StatusCode::OK);
    for endpoint in ["Download", "File"] {
        let path = format!("/Items/{}/{endpoint}", c.item.simple());
        let response = get(&path).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "GET {path}");
        assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
    }
}

fn check_missing((status, headers, body): &(StatusCode, HeaderMap, Vec<u8>)) {
    assert_eq!(*status, StatusCode::NOT_FOUND);
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json; charset=utf-8")
    );
    let problem: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(problem["title"], "Not Found");
    assert_eq!(problem["status"], 404);
    for name in [
        header::CONTENT_DISPOSITION,
        header::CONTENT_RANGE,
        header::LAST_MODIFIED,
    ] {
        assert!(!headers.contains_key(name));
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn losing_access_hides_the_file_and_its_range_metadata(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    let range = Some("bytes=100-199");
    for endpoint in ["Download", "File"] {
        let path = format!("/Items/{}/{endpoint}", c.item.simple());
        let response = c.read("GET", &path, range, None).await;
        assert_eq!(response.0, StatusCode::PARTIAL_CONTENT, "GET {path}");
    }
    accounts::set_grant(&pool, c.admin, c.user, c.library, false)
        .await
        .unwrap();
    for endpoint in ["Download", "File"] {
        let absent = format!("/Items/{}/{endpoint}", Uuid::new_v4().simple());
        let missing = c.read("GET", &absent, range, None).await;
        check_missing(&missing);
        let path = format!("/Items/{}/{endpoint}", c.item.simple());
        let denied = c.read("GET", &path, range, None).await;
        assert!(denied == missing, "GET {path} distinguished a hidden title");
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn replacing_a_scanned_file_does_not_publish_the_replacement(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    tokio::fs::write(c.dir.path().join("amber.mp4"), b"unscanned replacement")
        .await
        .unwrap();
    for endpoint in ["Download", "File"] {
        let path = format!("/Items/{}/{endpoint}", c.item.simple());
        check_missing(&c.read("GET", &path, None, None).await);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn utf8_filename_is_encoded_separately_from_the_safe_ascii_fallback(pool: PgPool) {
    let c = Library::import(&pool, "Lumière", "Lumière 100%.mp4", &clips::amber_mp4()).await;
    let path = format!("/Items/{}/Download", c.item);
    let (status, headers, _) = c.read("GET", &path, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        r#"attachment; filename="Lumi_re 100_.mp4"; filename*=UTF-8''Lumi%C3%A8re%20100%25.mp4"#
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn download_permission_is_live_on_both_routes_and_independent_of_direct_play(pool: PgPool) {
    use gms_store::policy::{self, Update};

    let c = Library::new(&pool, "mkv").await;
    for enabled in [false, true] {
        policy::update(
            &pool,
            c.admin,
            c.user,
            Update {
                enable_content_downloading: Some(enabled),
                ..Update::default()
            },
        )
        .await
        .unwrap();
        for endpoint in ["Download", "File"] {
            let path = format!("/Items/{}/{endpoint}", c.item);
            for method in ["GET", "HEAD"] {
                let (status, headers, body) =
                    c.read(method, &path, Some("bytes=100-199"), None).await;
                if enabled {
                    assert!(status.is_success());
                } else {
                    assert_eq!(status, StatusCode::FORBIDDEN);
                    assert!(body.is_empty());
                    assert!(!headers.contains_key(header::CONTENT_DISPOSITION));
                    assert!(!headers.contains_key(header::LAST_MODIFIED));
                }
            }
        }
        if !enabled {
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM playback_slots")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(count, 0);
        }
        assert_eq!(
            c.read("GET", &c.url(".mkv"), None, None).await.2,
            clips::blue_mkv()
        );
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_stalled_original_transfer_rechecks_the_download_grant_on_renewal(pool: PgPool) {
    use gms_store::policy::{self, Update};
    use http_body_util::BodyExt;

    let c = Library::new(&pool, "mp4").await;
    let request = Request::get(format!("/Items/{}/Download", c.item))
        .header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{}""#, c.login.token),
        )
        .body(Body::empty())
        .unwrap();
    let response = c.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert!(first.len() < clips::amber_mp4().len());
    policy::update(
        &pool,
        c.admin,
        c.user,
        Update {
            enable_content_downloading: Some(false),
            ..Update::default()
        },
    )
    .await
    .unwrap();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    tokio::time::resume();
    assert!(
        body.frame().await.unwrap().is_err(),
        "the next chunk still exposed file bytes after renewal"
    );
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM playback_slots WHERE expires_at>clock_timestamp()",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(active, 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn cancelling_a_download_leaves_a_parallel_direct_play_alive(pool: PgPool) {
    use gms_store::policy::{self, Update};
    use http_body_util::BodyExt;

    let c = Library::new(&pool, "mp4").await;
    let open = async |uri: String| {
        let request = Request::get(uri)
            .header(
                header::AUTHORIZATION,
                format!(r#"MediaBrowser Token="{}""#, c.login.token),
            )
            .body(Body::empty())
            .unwrap();
        let reply = c.app.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let mut body = reply.into_body();
        assert!(body.frame().await.unwrap().is_ok());
        body
    };
    let mut play = open(c.url(".mp4")).await;
    let mut download = open(format!("/Items/{}/Download", c.item)).await;
    policy::update(
        &pool,
        c.admin,
        c.user,
        Update {
            enable_content_downloading: Some(false),
            ..Update::default()
        },
    )
    .await
    .unwrap();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    tokio::time::resume();
    assert!(download.frame().await.unwrap().is_err());
    assert!(
        play.frame().await.unwrap().is_ok(),
        "download cancellation interrupted the player"
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn downloads_cannot_be_adopted_as_playback_reports_or_bypass_the_stream_cap(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    sqlx::query("UPDATE users SET max_streams=1 WHERE id=$1")
        .bind(c.user)
        .execute(&pool)
        .await
        .unwrap();
    let path = format!("/Items/{}/File", c.item);
    for range in ["bytes=1-2", "bytes=3-4"] {
        assert_eq!(
            c.read("GET", &path, Some(range), None).await.0,
            StatusCode::PARTIAL_CONTENT
        );
    }
    let report = json!({"ItemId":c.item,"MediaSourceId":c.source,"PositionTicks":1});
    let (status, _, _) = c
        .read("POST", "/Sessions/Playing", None, Some(report))
        .await;
    assert!(
        status.is_client_error(),
        "a file read became an active playback"
    );
    assert_eq!(
        c.read("GET", &c.url(".mp4"), None, None).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
}
