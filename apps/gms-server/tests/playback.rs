// SPDX-License-Identifier: AGPL-3.0-or-later

//! Direct Play contracts for MP4 and MKV, using a local PostgreSQL cluster.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use gms_store::{
    accounts,
    catalog::{self, Item},
    scan,
    sessions::{self, Device, Login},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::fs;
use tempfile::TempDir;
use tower::ServiceExt;
use uuid::Uuid;

#[path = "playback/av1.rs"]
mod av1;
#[path = "playback/bitrate.rs"]
mod bitrate;
#[path = "../../../xtask/src/bin/fixtures/clips.rs"]
mod clips;
#[path = "playback/console.rs"]
mod console;
#[path = "playback/embedded_mkv.rs"]
mod embedded_mkv;
#[path = "playback/embedded_mp4.rs"]
mod embedded_mp4;
#[path = "playback/hdr.rs"]
mod hdr;
#[path = "playback/hls.rs"]
mod hls;
#[expect(
    clippy::duplicate_mod,
    reason = "The episode embeds the shared H.264 generator with a square picture"
)]
#[path = "../../../xtask/src/bin/long_episode/episode.rs"]
mod long_episode;
#[expect(
    clippy::duplicate_mod,
    reason = "The long movie compiles the shared H.264 generator with its own frame rate and dimensions"
)]
#[path = "../../../xtask/src/bin/long_movie/movie.rs"]
mod long_movie;
#[path = "playback/media_urls.rs"]
mod media_urls;
#[path = "playback/now_playing.rs"]
mod now_playing;
#[path = "playback/original.rs"]
mod original;
#[path = "playback/parts.rs"]
mod parts;
#[path = "playback/segments.rs"]
mod segments;
#[path = "playback/slots.rs"]
mod slots;
#[path = "playback/subtitle_delivery.rs"]
mod subtitle_delivery;
#[path = "playback/subtitle_search.rs"]
mod subtitle_search;
#[path = "playback/subtitle_uploads.rs"]
mod subtitle_uploads;
#[path = "support/worker.rs"]
mod worker;

fn original(container: &str) -> Vec<u8> {
    if container == "mp4" {
        clips::amber_mp4()
    } else {
        clips::blue_mkv()
    }
}

struct Library {
    app: Router,
    login: Login,
    library: Uuid,
    user: Uuid,
    admin: Uuid,
    item: Uuid,
    source: Uuid,
    dir: TempDir,
}

impl Library {
    async fn new(pool: &PgPool, container: &str) -> Self {
        Self::import(
            pool,
            "Amber",
            &format!("amber.{container}"),
            &original(container),
        )
        .await
    }

    async fn import(pool: &PgPool, title: &str, filename: &str, bytes: &[u8]) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let user = accounts::create_user(pool, admin, "Lee", "fixture".into())
            .await
            .unwrap();
        let library: Uuid = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES ('Films','movies') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        accounts::set_grant(pool, admin, user, library, true)
            .await
            .unwrap();
        let item = catalog::create_item(
            &mut pool.acquire().await.unwrap(),
            library,
            Item::Movie,
            title,
        )
        .await
        .unwrap();
        let (dir, source) =
            Self::scan_title(pool, admin, library, item, "Original", filename, bytes).await;
        let login = Self::login(pool, "Lee", "tablet").await;
        Self {
            app,
            login,
            library,
            user,
            admin,
            item,
            source,
            dir,
        }
    }

    async fn scan_title(
        pool: &PgPool,
        admin: Uuid,
        library: Uuid,
        item: Uuid,
        edition_name: &str,
        filename: &str,
        bytes: &[u8],
    ) -> (TempDir, Uuid) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join(filename), bytes).unwrap();
        let root_id = catalog::register_root(
            &mut pool.acquire().await.unwrap(),
            library,
            root.to_str().unwrap(),
        )
        .await
        .unwrap();
        scan::scan_root(pool, admin, root_id).await.unwrap();
        let mut db = pool.acquire().await.unwrap();
        let edition = catalog::edition(&mut db, item, edition_name).await.unwrap();
        let source: Uuid = sqlx::query_scalar("SELECT id FROM media_files WHERE root_id=$1")
            .bind(root_id)
            .fetch_one(&mut *db)
            .await
            .unwrap();
        catalog::link_file(&mut db, edition, source).await.unwrap();
        (dir, source)
    }

    async fn login(pool: &PgPool, username: &str, device: &str) -> Login {
        sessions::authenticate(
            pool,
            username,
            "fixture".into(),
            Device {
                id: device,
                name: device,
            },
        )
        .await
        .unwrap()
    }

    async fn read(
        &self,
        method: &str,
        path: &str,
        range: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut req = Request::builder().method(method).uri(path).header(
            header::AUTHORIZATION,
            format!(
                r#"MediaBrowser DeviceId="{}", Token="{}""#,
                self.login.session.external_id, self.login.token
            ),
        );
        if let Some(value) = range {
            req = req.header(header::RANGE, value);
        }
        let body = if let Some(value) = body {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        } else {
            Body::empty()
        };
        let result = self
            .app
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let (response, body) = result.into_parts();
        (
            response.status,
            response.headers,
            to_bytes(body, 2 * 1024 * 1024).await.unwrap().to_vec(),
        )
    }

    fn info(&self) -> String {
        format!("/Items/{}/PlaybackInfo", self.item.simple())
    }

    async fn get_json(&self, path: &str) -> Value {
        let (status, _, data) = self.read("GET", path, None, None).await;
        assert_eq!(status, StatusCode::OK, "GET {path}");
        serde_json::from_slice(&data).unwrap()
    }

    fn url(&self, container: &str) -> String {
        format!(
            "/Videos/{}/stream{container}?Static=true&MediaSourceId={}",
            self.item.simple(),
            self.source.simple()
        )
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn mp4_head_and_get_match_original(pool: PgPool) {
    check_source(&pool, "mp4").await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn matroska_head_and_get_match_original(pool: PgPool) {
    check_source(&pool, "mkv").await;
}

async fn check_source(pool: &PgPool, container: &str) {
    let fixture = Library::new(pool, container).await;
    let original = original(container);
    for (method, body) in [
        ("GET", None),
        (
            "POST",
            Some(json!({"MediaSourceId":fixture.source.simple().to_string()})),
        ),
    ] {
        let (status, _, data) = fixture.read(method, &fixture.info(), None, body).await;
        assert_eq!(status, StatusCode::OK);
        let info: Value = serde_json::from_slice(&data).unwrap();
        let source = &info["MediaSources"][0];
        assert_eq!(
            source["Container"],
            if container == "mp4" {
                "mov,mp4,m4a,3gp,3g2,mj2"
            } else {
                "mkv"
            }
        );
        assert_eq!(source["RunTimeTicks"], 20_000_000);
        assert_eq!(source["MediaStreams"][0]["Codec"], "h264");
        assert_eq!(source["MediaStreams"][0]["Width"], 64);
        assert_eq!(source["MediaStreams"][0]["Height"], 48);
        assert_eq!(source["Id"], fixture.source.simple().to_string());
        assert_eq!(source["Size"], original.len());
        assert_eq!(source["SupportsDirectPlay"], true);
        assert_eq!(source["SupportsTranscoding"], false);
        assert!(source.get("Path").is_none());
        assert!(Uuid::parse_str(info["PlaySessionId"].as_str().unwrap()).is_ok());
    }
    for suffix in [String::new(), format!(".{container}")] {
        let url = fixture.url(&suffix);
        let (status, headers, body) = fixture.read("HEAD", &url, None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_LENGTH], original.len().to_string());
        assert!(body.is_empty());
        let (status, _, body) = fixture.read("GET", &url, None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body == original,
            "GET payload differs from the original {container}"
        );
        for (start, end) in [(512, 1023), (100, 199)] {
            let (status, headers, body) = fixture
                .read("GET", &url, Some(&format!("bytes={start}-{end}")), None)
                .await;
            assert_eq!(status, StatusCode::PARTIAL_CONTENT);
            assert_eq!(
                headers[header::CONTENT_RANGE],
                format!("bytes {start}-{end}/{}", original.len())
            );
            assert_eq!(body, &original[start..=end]);
        }
        for start in [original.len(), original.len() + 1] {
            let (status, headers, body) = fixture
                .read("GET", &url, Some(&format!("bytes={start}-")), None)
                .await;
            assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
            assert_eq!(
                headers[header::CONTENT_RANGE],
                format!("bytes */{}", original.len())
            );
            let mime = if container == "mp4" {
                "video/mp4"
            } else {
                "video/x-matroska"
            };
            assert_eq!(
                headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()),
                Some(mime)
            );
            assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
            assert_eq!(headers[header::CONTENT_LENGTH], "0");
            assert!(body.is_empty());
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn malformed_playback_ids_follow_session_validation_and_do_not_start_a_play(pool: PgPool) {
    let fixture = Library::new(&pool, "mp4").await;
    for (url, methods) in [
        ("/Items/wrong/PlaybackInfo", ["GET", "POST"]),
        ("/Videos/wrong/stream?static=true", ["GET", "HEAD"]),
        ("/Videos/wrong/stream.mp4?static=true", ["GET", "HEAD"]),
    ] {
        for method in methods {
            let (status, headers, body) = fixture
                .read(method, url, None, (method == "POST").then(|| json!({})))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(
                headers[header::CONTENT_TYPE],
                "application/json; charset=utf-8"
            );
            if method == "HEAD" {
                assert!(body.is_empty());
            } else {
                let problem: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(problem["status"], 400);
                assert_eq!(
                    problem["errors"],
                    json!({"itemId":["The value 'wrong' is not valid."]})
                );
            }
            let denied = fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(url)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
            assert!(to_bytes(denied.into_body(), 1024).await.unwrap().is_empty());
        }
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM playback_sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn wrong_source_replaced_file_and_revoked_grant_never_supply_bytes(pool: PgPool) {
    let fixture = Library::new(&pool, "mp4").await;
    let url = fixture.url(".mp4");
    let other: Uuid = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Restricted','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut db = pool.acquire().await.unwrap();
    let root = catalog::register_root(&mut db, other, "/fixture/hidden")
        .await
        .unwrap();
    let hidden = Uuid::new_v4();
    catalog::save_file(&mut db, other, root, hidden, "hidden.mp4")
        .await
        .unwrap();
    drop(db);
    let spoof = url.replace(
        &fixture.source.simple().to_string(),
        &hidden.simple().to_string(),
    );
    for path in [spoof, fixture.url(".mkv")] {
        let (status, _, body) = fixture.read("GET", &path, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.is_empty());
    }
    let (status, _, body) = fixture
        .read(
            "POST",
            &fixture.info(),
            None,
            Some(json!({"MediaSourceId":hidden})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.is_empty());
    fs::write(
        fixture.dir.path().join("amber.mp4"),
        b"unscanned replacement",
    )
    .unwrap();
    let (status, _, body) = fixture.read("GET", &url, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.is_empty());
    accounts::set_grant(&pool, fixture.admin, fixture.user, fixture.library, false)
        .await
        .unwrap();
    for path in [fixture.info(), url] {
        let (status, _, body) = fixture.read("GET", &path, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.is_empty());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn all_playback_routes_require_a_live_session_and_reject_user_substitution(pool: PgPool) {
    let fixture = Library::new(&pool, "mp4").await;
    for (url, methods) in [
        (fixture.info(), ["GET", "POST"]),
        (fixture.url(""), ["GET", "HEAD"]),
        (fixture.url(".mp4"), ["GET", "HEAD"]),
    ] {
        for method in methods {
            let response = fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(&url)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
    }
    let body = Some(json!({"UserId":fixture.admin}));
    assert_eq!(
        fixture.read("POST", &fixture.info(), None, body).await.0,
        StatusCode::FORBIDDEN
    );
    let query = format!("{}&DeviceId=wrong", fixture.url(""));
    assert_eq!(
        fixture.read("GET", &query, None, None).await.0,
        StatusCode::FORBIDDEN
    );
    let path = format!("{}?userId={}", fixture.info(), fixture.admin);
    assert_eq!(
        fixture.read("GET", &path, None, None).await.0,
        StatusCode::FORBIDDEN
    );
    let path = format!("{}&MediaSourceId=bad", fixture.url(""));
    assert_eq!(
        fixture.read("GET", &path, None, None).await.0,
        StatusCode::BAD_REQUEST
    );
    let path = format!("{}&container=mkv", fixture.url(""));
    assert_eq!(
        fixture.read("GET", &path, None, None).await.0,
        StatusCode::NOT_FOUND
    );
    let body = Some(json!({"EnableDirectPlay":false,"EnableDirectStream":false}));
    let (_, _, data) = fixture.read("POST", &fixture.info(), None, body).await;
    let info: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(info["ErrorCode"], "NoCompatibleStream");
    assert_eq!(info["MediaSources"], json!([]));
}

// #10, #54. Jellyfin OpenAPI 12.4.0 PlaybackInfo and subtitle stream routes.
// Sidecars are added to an already scanned source, without rescanning the video.
const SRT: &[u8] = b"1\n00:00:00,000 --> 00:00:01,000\nGuten Tag\n\n";
const ASS: &[u8] = b"[Script Info]\nScriptType: v4.00+\n\n[Events]\n\
    Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
    Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,[Birds chirp]\n";
const VTT: &[u8] = b"WEBVTT\n\n00:00.000 --> 00:01.000\nHello\n\n";
// Synthetic PGS display set with an empty 1920x1080 composition and an end segment.
const SUP: &[u8] = &[
    0x50, 0x47, 0, 0, 0, 0, 0, 0, 0, 0, 0x16, 0, 11, 0x07, 0x80, 0x04, 0x38, 0x10, 0, 0, 0x80, 0,
    0, 0, 0x50, 0x47, 0, 0, 0, 0, 0, 0, 0, 0, 0x80, 0, 0,
];

async fn external_subtitles(movie: &Library, method: &str) -> Vec<Value> {
    let body = (method == "POST").then(|| json!({"MediaSourceId":movie.source}));
    let (status, _, data) = movie.read(method, &movie.info(), None, body).await;
    assert_eq!(status, StatusCode::OK);
    let info: Value = serde_json::from_slice(&data).unwrap();
    let source = &info["MediaSources"][0];
    assert_eq!(source["Id"], movie.source.simple().to_string());
    let streams = source["MediaStreams"].as_array().unwrap();
    let mut indices = std::collections::BTreeSet::new();
    for stream in streams {
        assert!(
            indices.insert(stream["Index"].as_u64().unwrap()),
            "duplicate stream index"
        );
    }
    streams
        .iter()
        .filter(|stream| stream["Type"] == "Subtitle" && stream["IsExternal"] == true)
        .cloned()
        .collect()
}

async fn check_external_subtitles(pool: &PgPool, container: &str) {
    let movie = Library::new(pool, container).await;
    let sidecars = [
        ("amber.de.default.forced.srt", "subrip", "srt", SRT),
        ("amber.en.sdh.ass", "ass", "ass", ASS),
        ("amber.vtt", "webvtt", "vtt", VTT),
        ("amber.SUP", "hdmv_pgs_subtitle", "sup", SUP),
    ];
    for (filename, _, _, bytes) in sidecars {
        fs::write(movie.dir.path().join(filename), bytes).unwrap();
    }
    fs::write(movie.dir.path().join("another.de.srt"), SRT).unwrap();
    let get = external_subtitles(&movie, "GET").await;
    let post = external_subtitles(&movie, "POST").await;
    assert_eq!(get.len(), sidecars.len());
    assert_eq!(post.len(), sidecars.len());
    for (_, codec, ext, original) in sidecars {
        let track = get
            .iter()
            .find(|t| t["Codec"] == codec)
            .expect("missing external codec");
        assert!(
            post.contains(track),
            "POST omitted or changed the {codec} stream"
        );
        if codec == "subrip" {
            assert_eq!(track["Language"], "de");
        } else if codec == "ass" {
            assert_eq!(track["Language"], "en");
        }
        assert_eq!(track["IsDefault"], codec == "subrip");
        assert_eq!(track["IsForced"], codec == "subrip");
        assert_eq!(track["IsHearingImpaired"], codec == "ass");
        assert_eq!(track["IsTextSubtitleStream"], ext != "sup");
        assert_eq!(track["SupportsExternalStream"], true);
        assert_eq!(track["DeliveryMethod"], "External");
        assert!(track.get("Path").is_none());
        let index = track["Index"].as_u64().unwrap();
        let base = format!(
            "/Videos/{}/{}/Subtitles/{index}/Stream",
            movie.item.simple(),
            movie.source.simple()
        );
        let url = track["DeliveryUrl"].as_str().unwrap();
        assert_eq!(url, format!("{base}.{ext}"));
        for method in ["GET", "HEAD"] {
            let (status, headers, body) = movie.read(method, url, None, None).await;
            assert_eq!(status, StatusCode::OK, "{method} {url}");
            assert_eq!(headers[header::CONTENT_LENGTH], original.len().to_string());
            assert!(
                headers.get_all(header::CACHE_CONTROL).iter().all(|v| !v
                    .to_str()
                    .unwrap()
                    .to_ascii_lowercase()
                    .contains("max-age"))
            );
            assert_eq!(body, if method == "GET" { original } else { &[] });
        }
        if matches!(ext, "srt" | "ass") {
            let (status, _, data) = movie.read("GET", &format!("{base}.vtt"), None, None).await;
            assert_eq!(status, StatusCode::OK);
            let line = if ext == "srt" {
                "Guten Tag"
            } else {
                "[Birds chirp]"
            };
            assert_eq!(
                data,
                format!("WEBVTT\n\n00:00:00.000 --> 00:00:01.000\n{line}").as_bytes()
            );
        }
        let other_ext = if ext == "srt" { "sup" } else { "srt" };
        missing_subtitle(&movie, &format!("{base}.{other_ext}")).await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn external_subtitles_mp4_advertises_and_delivers_originals(pool: PgPool) {
    check_external_subtitles(&pool, "mp4").await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn external_subtitles_mkv_advertises_and_delivers_originals(pool: PgPool) {
    check_external_subtitles(&pool, "mkv").await;
}

async fn missing_subtitle(movie: &Library, path: &str) {
    for method in ["GET", "HEAD"] {
        let (status, _, body) = movie.read(method, path, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
        assert!(body.is_empty());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn external_subtitles_refresh_srt_without_reusing_deleted_indices(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    assert!(external_subtitles(&movie, "GET").await.is_empty());
    let file = movie.dir.path().join("amber.de.default.forced.srt");
    fs::write(&file, SRT).unwrap();
    let tracks = external_subtitles(&movie, "GET").await;
    assert_eq!(tracks.len(), 1, "newly added SRT must appear exactly once");
    let url = tracks[0]["DeliveryUrl"].as_str().unwrap();
    assert_eq!(movie.read("GET", url, None, None).await.2, SRT);
    let revision = b"1\n00:00:00,000 --> 00:00:01,000\nGute Zeit\n\n";
    assert_eq!(revision.len(), SRT.len());
    fs::write(&file, revision).unwrap();
    assert_eq!(movie.read("GET", url, None, None).await.2, revision);
    let refreshed = external_subtitles(&movie, "POST").await;
    assert_eq!(refreshed.len(), 1);
    assert_eq!(refreshed[0]["DeliveryUrl"], url);
    fs::write(
        movie.dir.path().join("amber.fr.srt"),
        b"1\n00:00:00,000 --> 00:00:01,000\nBonjour\n\n",
    )
    .unwrap();
    let both = external_subtitles(&movie, "GET").await;
    assert_eq!(both.len(), 2);
    let french = both.iter().find(|t| t["Language"] == "fr").unwrap();
    assert_eq!(movie.read("GET", url, None, None).await.2, revision);
    fs::remove_file(file).unwrap();
    missing_subtitle(&movie, url).await;
    let replacement = external_subtitles(&movie, "GET").await;
    assert_eq!(replacement.len(), 1);
    assert_eq!(replacement[0]["Language"], "fr");
    assert_eq!(replacement[0]["Index"], french["Index"]);
    assert_ne!(replacement[0]["Index"], tracks[0]["Index"]);
    fs::write(
        movie.dir.path().join("amber.cs.srt"),
        b"1\n00:00:00,000 --> 00:00:01,000\nAhoj\n\n",
    )
    .unwrap();
    let added = external_subtitles(&movie, "POST").await;
    assert_eq!(added.len(), 2);
    assert!(added.iter().all(|t| t["Index"] != tracks[0]["Index"]));
    assert!(
        added
            .iter()
            .any(|t| t["Language"] == "fr" && t["Index"] == french["Index"])
    );
    missing_subtitle(&movie, url).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn external_subtitles_recheck_session_source_grant_and_file(pool: PgPool) {
    let mut movie = Library::new(&pool, "mkv").await;
    let file = movie.dir.path().join("amber.de.srt");
    fs::write(&file, SRT).unwrap();
    let tracks = external_subtitles(&movie, "GET").await;
    assert_eq!(tracks.len(), 1);
    let url = tracks[0]["DeliveryUrl"].as_str().unwrap();
    assert_eq!(movie.read("GET", url, None, None).await.2, SRT);
    for method in ["GET", "HEAD"] {
        let request = Request::builder()
            .method(method)
            .uri(url)
            .body(Body::empty())
            .unwrap();
        let response = movie.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let (_other_dir, other) = Library::scan_title(
        &pool,
        movie.admin,
        movie.library,
        movie.item,
        "Other",
        "other.mkv",
        &original("mkv"),
    )
    .await;
    let wrong = url.replace(
        &movie.source.simple().to_string(),
        &other.simple().to_string(),
    );
    missing_subtitle(&movie, &wrong).await;
    accounts::create_user(&pool, movie.admin, "Sam", "fixture".into())
        .await
        .unwrap();
    let lee = movie.login;
    movie.login = Library::login(&pool, "Sam", "phone").await;
    missing_subtitle(&movie, url).await;
    movie.login = lee;
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("hidden.srt");
        fs::write(&target, SRT).unwrap();
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(target, &file).unwrap();
        missing_subtitle(&movie, url).await;
        fs::remove_file(&file).unwrap();
        fs::write(&file, SRT).unwrap();
    }
    assert_eq!(movie.read("GET", url, None, None).await.2, SRT);
    accounts::set_grant(&pool, movie.admin, movie.user, movie.library, false)
        .await
        .unwrap();
    missing_subtitle(&movie, url).await;
}

// #6, Jellyfin 12.4.0, original Interval v1. The reference returned the
// unmodified MP4 and identified both tracks in PlaybackInfo. These tests run
// against the local HTTP router, without involving either device app.
async fn interval(pool: &PgPool) -> (Library, Vec<u8>) {
    let bytes = long_movie::build();
    assert_eq!(bytes.len(), 1_731_124);
    let movie = Library::import(pool, "Interval (2026)", "Interval (2026).mp4", &bytes).await;
    (movie, bytes)
}

// Jellyfin 12.4.0 reports the container family at item level and the
// short file container inside MediaSources on details. PlaybackInfo uses
// the family again. Plezy 2.26.0 Linux shows duration from the item.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn interval_details_distinguish_the_mp4_file_from_its_container_family(pool: PgPool) {
    let (movie, _) = interval(&pool).await;
    let path = format!("/Users/{}/Items/{}", movie.user, movie.item);
    let detail = movie.get_json(&path).await;
    let info = interval_info(&movie).await;
    for row in [
        &detail,
        &movie.get_json("/Items?Recursive=true").await["Items"][0],
        &movie.get_json("/Items/Latest").await[0],
    ] {
        assert_eq!(row["RunTimeTicks"], 38_600_000_000_i64);
        assert_eq!(row["Container"], "mov,mp4,m4a,3gp,3g2,mj2");
        assert_eq!(row["VideoType"], "VideoFile");
    }
    assert_eq!(detail["MediaSources"][0]["Container"], "mp4");
    assert_eq!(detail["Width"], 64);
    assert_eq!(detail["Height"], 32);
    assert_eq!(info["MediaSources"][0]["Container"], detail["Container"]);
}

async fn interval_info(movie: &Library) -> Value {
    let info = movie.get_json(&movie.info()).await;
    assert_eq!(
        info["MediaSources"][0]["Id"],
        movie.source.simple().to_string()
    );
    info
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn interval_playback_info_matches_jellyfin_12_4_video_and_audio(pool: PgPool) {
    let (movie, _) = interval(&pool).await;
    let info = interval_info(&movie).await;
    let source = &info["MediaSources"][0];
    assert_eq!(source["Size"], 1_731_124);
    assert_eq!(source["RunTimeTicks"], 38_600_000_000_i64);
    check_avc_aac(source, 64);
}

fn check_avc_aac(source: &Value, width: u32) {
    let streams = source["MediaStreams"].as_array().unwrap();
    assert_eq!(streams.len(), 2);
    let video = &streams[0];
    assert_eq!(video["Type"], "Video");
    assert_eq!(video["Codec"], "h264");
    assert_eq!(video["Width"], width);
    assert_eq!(video["Height"], 32);
    let audio = &streams[1];
    assert_eq!(audio["Type"], "Audio");
    assert_eq!(audio["Codec"], "aac");
    assert_eq!(audio["Channels"], 1);
    assert_eq!(audio["SampleRate"], 32_000);
}

const RESUME: &str = "/UserItems/Resume";
const MIDPOINT: i64 = 19_300_000_000;

async fn play_original(movie: &Library, expected: &[u8]) {
    let (status, headers, body) = movie.read("GET", &movie.url(".mp4"), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_LENGTH], "1731124");
    assert!(body == expected, "Direct Play changed the original MP4");
}

async fn report(client: &Library, item: Uuid, info: &Value, path: &str, ticks: i64) {
    let report = json!({
        "PlaySessionId": info["PlaySessionId"],
        "MediaSourceId": info["MediaSources"][0]["Id"],
        "ItemId": item.simple().to_string(),
        "PositionTicks": ticks,
    });
    let (status, _, bytes) = client.read("POST", path, None, Some(report)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "POST {path}");
    assert!(bytes.is_empty());
}

async fn report_stop(client: &Library, item: Uuid, info: &Value, midpoint: i64) {
    for (path, ticks) in [
        ("/Sessions/Playing", 0),
        ("/Sessions/Playing/Progress", midpoint),
        ("/Sessions/Playing/Stopped", midpoint),
    ] {
        report(client, item, info, path, ticks).await;
    }
}

async fn restart_on_television(pool: &PgPool, mut movie: Library) -> (Library, Login) {
    drop(movie.app);
    movie.app = gms_server::router(pool.clone()).await.unwrap();
    let next = Library::login(pool, "Lee", "television").await;
    assert_eq!(next.session.user_id, movie.login.session.user_id);
    assert_ne!(next.session.device_id, movie.login.session.device_id);
    assert_ne!(next.session.id, movie.login.session.id);
    let first = std::mem::replace(&mut movie.login, next);
    (movie, first)
}

async fn handoff(pool: &PgPool) -> (Library, Vec<u8>, Login) {
    let (movie, original) = interval(pool).await;
    let info = interval_info(&movie).await;
    play_original(&movie, &original).await;
    report_stop(&movie, movie.item, &info, MIDPOINT).await;
    let (movie, first) = restart_on_television(pool, movie).await;
    (movie, original, first)
}

async fn first_resume(movie: &Library) -> Result<i64, &'static str> {
    // Limit only the test's wait for HTTP. The expected position is exact.
    let (status, _, body) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        movie.read("GET", RESUME, None, None),
    )
    .await
    .map_err(|_| "GET /UserItems/Resume did not respond")?;
    if status != StatusCode::OK {
        return Err("GET /UserItems/Resume failed");
    }
    let page: Value = serde_json::from_slice(&body)
        .map_err(|_| "GET /UserItems/Resume returned no valid JSON")?;
    let item = &page["Items"][0];
    if page["TotalRecordCount"] != 1
        || page["Items"].as_array().map(Vec::len) != Some(1)
        || item["Id"] != movie.item.simple().to_string()
        || item["Type"] != "Movie"
    {
        return Err("GET /UserItems/Resume did not return the stopped movie");
    }
    item["UserData"]["PlaybackPositionTicks"]
        .as_i64()
        .ok_or("GET /UserItems/Resume omitted PlaybackPositionTicks")
}

// T1. The first read by the second device must match the confirmed HTTP
// position observed on Jellyfin 12.4.0, without a retry or a seek.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn interval_resume_is_exact_on_another_device_after_router_restart(pool: PgPool) {
    let (movie, original, _) = handoff(&pool).await;
    assert_eq!(first_resume(&movie).await, Ok(19_300_000_000));
    play_original(&movie, &original).await;
}

async fn withhold_resume(
    request: Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let suppress = request.uri().path() == RESUME;
    let response = next.run(request).await;
    if suppress {
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "control requires a live resume route"
        );
        return std::future::pending().await;
    }
    response
}

// T4. Drop just the second device's resume response. Playback still works
// and must never be treated as evidence of a successful handoff.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn interval_resume_control_identifies_the_missing_reply_despite_direct_play(pool: PgPool) {
    let (mut movie, original, _) = handoff(&pool).await;
    movie.app = movie.app.layer(axum::middleware::from_fn(withhold_resume));
    play_original(&movie, &original).await;
    assert_eq!(
        first_resume(&movie).await,
        Err("GET /UserItems/Resume did not respond")
    );
}

async fn check_page(client: &Library, path: &str, expected: &[(Uuid, &str, i64)]) {
    let page = client.get_json(path).await;
    assert_eq!(page["TotalRecordCount"], expected.len(), "GET {path}");
    let rows = page["Items"].as_array().unwrap();
    assert_eq!(rows.len(), expected.len());
    for (row, (item, kind, ticks)) in rows.iter().zip(expected) {
        assert_eq!(row["Id"], item.simple().to_string(), "GET {path}");
        assert_eq!(row["Type"], *kind);
        assert_eq!(
            row["UserData"]["PlaybackPositionTicks"], *ticks,
            "GET {path} {kind}"
        );
    }
}

const EPISODE_FILE: &str = "Wave - S01E01.mkv";

async fn add_episode(pool: &PgPool, client: &Library, bytes: &[u8]) -> (TempDir, Uuid, Uuid) {
    let shows =
        sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ('TV','shows') RETURNING id")
            .fetch_one(pool)
            .await
            .unwrap();
    accounts::set_grant(pool, client.admin, client.user, shows, true)
        .await
        .unwrap();
    let mut db = pool.acquire().await.unwrap();
    let series_id = catalog::create_item(&mut db, shows, Item::Series, "Wave")
        .await
        .unwrap();
    let season = Item::Season {
        series_id,
        number: 1,
    };
    let season_id = catalog::create_item(&mut db, shows, season, "Season 1")
        .await
        .unwrap();
    let pilot = Item::Episode {
        season_id,
        number: 1,
    };
    let episode = catalog::create_item(&mut db, shows, pilot, "Pilot")
        .await
        .unwrap();
    drop(db);
    let (dir, file) = Library::scan_title(
        pool,
        client.admin,
        shows,
        episode,
        "Original",
        EPISODE_FILE,
        bytes,
    )
    .await;
    (dir, episode, file)
}

// #6. Plezy 2.26.0 Linux opens the account-scoped detail before PlaybackInfo.
// Jellyfin 12.4.0 returns the same MKV source on both detail paths.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_episode_details_include_tracks_without_starting_playback(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    let (_dir, episode, file) = add_episode(&pool, &c, &long_episode::build()).await;
    let path = format!("/Items/{}", episode.simple());
    let legacy = format!(
        "/Users/{}{path}?Fields=MediaSources,MediaStreams",
        c.user.simple()
    );
    let body = c.get_json(&legacy).await;
    assert_eq!(body, c.get_json(&path).await);
    assert_eq!(body["Type"], "Episode");
    assert_eq!(body["RunTimeTicks"], 19_200_000_000_i64);
    assert_eq!(body["Width"], 32);
    assert_eq!(body["Height"], 32);
    assert_eq!(body["Container"], "mkv");
    let source = &body["MediaSources"][0];
    assert_eq!(source["Id"], file.simple().to_string());
    assert_eq!(source["Container"], "mkv");
    assert_eq!(source["DefaultAudioStreamIndex"], 1);
    assert_eq!(source["SupportsDirectPlay"], true);
    assert_eq!(source["RunTimeTicks"], 19_200_000_000_i64);
    assert_eq!(source["MediaStreams"], body["MediaStreams"]);
    assert!(source.get("Path").is_none());
    assert!(body.get("PlaySessionId").is_none());
    check_avc_aac(source, 32);
    let (sessions, slots): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM playback_sessions), (SELECT count(*) FROM playback_slots)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((sessions, slots), (0, 0));
    let info = c.get_json(&format!("{path}/PlaybackInfo")).await;
    assert_eq!(body["MediaSources"], info["MediaSources"]);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plezy_item_details_require_owner_and_current_movie_grant(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    let item = format!("/Items/{}", c.item.simple());
    let path = format!("/Users/{}{item}", c.user.simple());
    for spoof in [
        format!("/Users/{}{item}", c.admin),
        format!("{path}?UserId={}", c.admin),
    ] {
        assert_eq!(
            c.read("GET", &spoof, None, None).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let movie = c.get_json(&path).await;
    assert_eq!(
        movie["MediaSources"][0]["Id"],
        c.source.simple().to_string()
    );
    assert!(
        movie["MediaSources"][0]
            .get("DefaultAudioStreamIndex")
            .is_none()
    );
    accounts::set_grant(&pool, c.admin, c.user, c.library, false)
        .await
        .unwrap();
    let (status, _, bytes) = c.read("GET", &path, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(bytes, c.read("GET", &item, None, None).await.2);
}

// #6 T2, Jellyfin 12.4.0 with the original 32-minute Matroska episode.
// Return to the first device's existing session after the second one stops.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn episode_resume_returns_to_first_device_without_moving_the_film(pool: PgPool) {
    let (mut client, original_film, tablet) = handoff(&pool).await;
    assert_eq!(first_resume(&client).await, Ok(19_300_000_000));
    let bytes = long_episode::build();
    let (dir, episode, file) = add_episode(&pool, &client, &bytes).await;
    let id = episode.simple();
    let info = client.get_json(&format!("/Items/{id}/PlaybackInfo")).await;
    let source = &info["MediaSources"][0];
    assert_eq!(source["Id"], file.simple().to_string());
    assert_eq!(source["Size"], 1_382_640);
    assert_eq!(source["RunTimeTicks"], 19_200_000_000_i64);
    check_avc_aac(source, 32);
    let url = format!(
        "/Videos/{id}/stream.mkv?Static=true&MediaSourceId={}",
        file.simple()
    );
    let (status, headers, body) = client.read("GET", &url, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_LENGTH], "1382640");
    assert!(body == bytes, "Direct Play changed the original MKV");
    report_stop(&client, episode, &info, 9_600_000_000).await;

    client.login = tablet;
    let current = (episode, "Episode", 9_600_000_000);
    check_page(
        &client,
        RESUME,
        &[current, (client.item, "Movie", 19_300_000_000)],
    )
    .await;
    // #43. Jellyfin 12.4.0 with both titles halfway through. A valid
    // include list takes precedence over exclusions, including overlaps.
    let film = (client.item, "Movie", MIDPOINT);
    for (query, expected) in [
        ("mediaTypes=Video", &[current, film][..]),
        (
            "mediaTypes=Video&includeItemTypes=Movie&includeItemTypes=Episode",
            &[current, film],
        ),
        ("mediaTypes=Audio", &[]),
        ("mediaTypes=Audio,Video", &[current, film]),
        ("mediaTypes=Audio&MediaTypes=VIDEO", &[current, film]),
        ("includeItemTypes=Movie", &[film]),
        ("includeItemTypes=Episode", &[current]),
        ("mediaTypes=Video&includeItemTypes=Movie", &[film]),
        ("mediaTypes=Video&includeItemTypes=Episode", &[current]),
        ("mediaTypes=Video&excludeItemTypes=Episode", &[film]),
        (
            "mediaTypes=Video&excludeItemTypes=Movie&excludeItemTypes=Episode",
            &[],
        ),
        (
            "mediaTypes=Video&includeItemTypes=Movie,Episode&excludeItemTypes=Episode",
            &[current, film],
        ),
        ("mediaTypes=Video&includeItemTypes=Season", &[]),
        (
            "mediaTypes=Video&includeItemTypes=Document",
            &[current, film],
        ),
        (
            "mediaTypes=Video&includeItemTypes=Document&excludeItemTypes=Movie",
            &[current],
        ),
        (
            "mediaTypes=video&IncludeItemTypes=movie%2CDocument&limit=1",
            &[film],
        ),
    ] {
        check_page(&client, &format!("{RESUME}?{query}"), expected).await;
    }
    let empty = client
        .get_json(&format!(
            "{RESUME}?mediaTypes=Video&includeItemTypes=Movie&startIndex=1&limit=1"
        ))
        .await;
    assert_eq!(empty["TotalRecordCount"], 1);
    assert_eq!(empty["StartIndex"], 1);
    assert_eq!(empty["Items"], json!([]));
    check_page(&client, "/Shows/NextUp", &[current]).await;
    check_page(&client, "/Shows/NextUp?enableResumable=false", &[]).await;
    assert!(fs::read(dir.path().join(EPISODE_FILE)).unwrap() == bytes);
    assert!(fs::read(client.dir.path().join("Interval (2026).mp4")).unwrap() == original_film);
}

// #5 T1–T3. Local GMS acceptance scenarios using Jellyfin OpenAPI 12.4.0
// requests and synthetic files. The two devices are independent logins.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn acceptance_selected_cut_survives_device_and_router_change(pool: PgPool) {
    let (movie, original) = interval(&pool).await;
    let abridged = clips::amber_mp4();
    let (_dir, other) = Library::scan_title(
        &pool,
        movie.admin,
        movie.library,
        movie.item,
        "Abridged",
        "Short.mp4",
        &abridged,
    )
    .await;
    let editions = catalog::choices(
        &mut pool.acquire().await.unwrap(),
        movie.library,
        movie.item,
    )
    .await
    .unwrap();
    let selected = editions.iter().find(|e| e.file_id == movie.source).unwrap();
    let hits = movie
        .get_json("/Items?searchTerm=Interval&includeItemTypes=Movie")
        .await;
    assert_eq!(hits["TotalRecordCount"], 1);
    assert_eq!(hits["Items"][0]["Id"], movie.item.simple().to_string());
    let choices = movie.get_json(&movie.info()).await;
    let sources = choices["MediaSources"].as_array().unwrap();
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0]["Id"], other.simple().to_string());
    assert_eq!(sources[1]["Name"], "Original");
    let id = sources[1]["Id"].as_str().unwrap();
    assert_eq!(id, movie.source.simple().to_string());
    let info = movie
        .get_json(&format!("{}?MediaSourceId={id}", movie.info()))
        .await;
    let [source] = info["MediaSources"].as_array().unwrap().as_slice() else {
        panic!("Only the selected edition should be returned");
    };
    assert_eq!(source["Id"], id);
    assert_eq!(source["SupportsDirectPlay"], true);
    assert_eq!(source["SupportsTranscoding"], false);
    assert_eq!(source["RunTimeTicks"], 2 * MIDPOINT);
    play_original(&movie, &original).await;
    report_stop(&movie, movie.item, &info, MIDPOINT).await;

    let (movie, _) = restart_on_television(&pool, movie).await;
    let page = movie.get_json(RESUME).await;
    assert_eq!(page["TotalRecordCount"], 1);
    let row = &page["Items"][0];
    assert_eq!(row["Id"], movie.item.simple().to_string());
    assert_eq!(row["UserData"]["PlaybackPositionTicks"], MIDPOINT);
    assert_eq!(
        row["UserData"]["Key"],
        selected.edition_id.simple().to_string()
    );
    assert_eq!(row["MediaSources"], json!([{"Id":id}]));
    let (status, headers, bytes) = movie
        .read("GET", &movie.url(".mp4"), Some("bytes=512-1023"), None)
        .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        headers[header::CONTENT_RANGE],
        format!("bytes 512-1023/{}", original.len())
    );
    assert_ne!(&original[512..1024], &abridged[512..1024]);
    assert!(bytes == original[512..1024], "Wrong bytes after handoff");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn acceptance_known_episode_and_source_ids_cannot_bypass_a_library_grant(pool: PgPool) {
    let mut client = Library::new(&pool, "mp4").await;
    let bytes = clips::blue_mkv();
    let (_dir, episode, file) = add_episode(&pool, &client, &bytes).await;
    // The local posters.rs fixture, a single 8-bit gray pixel.
    let poster = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0\x3a\x7e\x9b\x55\
                   \0\0\0\x0dIDAT\x78\x01\x01\x02\0\xfd\xff\0\x80\0\x82\0\x81\xc3\x6e\x25\xe0\
                   \0\0\0\0IEND\xae\x42\x60\x82";
    gms_store::posters::save(&mut pool.acquire().await.unwrap(), episode, poster)
        .await
        .unwrap();
    let id = episode.simple().to_string();
    let file = file.simple().to_string();
    let detail = format!("/Items/{id}");
    let image = format!("{detail}/Images/Primary");
    let info = format!("{detail}/PlaybackInfo?MediaSourceId={file}");
    let stream = format!("/Videos/{id}/stream.mkv?Static=true&MediaSourceId={file}");
    let range = Some("bytes=512-1023");
    let searches = [
        ("/Items?searchTerm=Pilot", "Items"),
        ("/Search/Hints?searchTerm=Pilot", "SearchHints"),
    ];
    for (path, key) in searches {
        let hits = client.get_json(path).await;
        assert_eq!(hits["TotalRecordCount"], 1);
        assert_eq!(hits[key][0]["Id"], id);
    }
    assert_eq!(client.get_json(&detail).await["Name"], "Pilot");
    let (status, _, image_bytes) = client.read("GET", &image, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(image_bytes, poster);
    assert_eq!(client.get_json(&info).await["MediaSources"][0]["Id"], file);
    let (status, _, data) = client.read("GET", &stream, range, None).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(data, &bytes[512..1024]);

    let restricted = accounts::create_user(&pool, client.admin, "Jo", "fixture".into())
        .await
        .unwrap();
    accounts::set_grant(&pool, client.admin, restricted, client.library, true)
        .await
        .unwrap();
    client.login = Library::login(&pool, "Jo", "phone").await;
    assert_eq!(client.login.session.user_id, restricted);
    assert_eq!(
        client.get_json(&format!("/Items/{}", client.item)).await["Name"],
        "Amber"
    );
    for (path, key) in searches {
        let hits = client.get_json(path).await;
        assert_eq!(hits["TotalRecordCount"], 0);
        assert_eq!(hits[key], json!([]));
    }
    for (path, range) in [
        (&detail, None),
        (&image, None),
        (&info, None),
        (&stream, range),
    ] {
        let absent = path
            .replace(&id, &Uuid::new_v4().simple().to_string())
            .replace(&file, &Uuid::new_v4().simple().to_string());
        let denied = client.read("GET", path, range, None).await;
        assert_eq!(denied.0, StatusCode::NOT_FOUND, "GET {path}");
        assert_eq!(
            denied,
            client.read("GET", &absent, range, None).await,
            "GET {path}"
        );
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn acceptance_late_reports_do_not_replace_a_newer_stop_or_extend_history(pool: PgPool) {
    const MINUTE: i64 = 600_000_000;
    let (movie, _) = interval(&pool).await;
    let first = interval_info(&movie).await;
    report_stop(&movie, movie.item, &first, 20 * MINUTE).await;
    assert_eq!(first_resume(&movie).await, Ok(20 * MINUTE));
    let second = interval_info(&movie).await;
    assert_ne!(first["PlaySessionId"], second["PlaySessionId"]);
    report_stop(&movie, movie.item, &second, 12 * MINUTE).await;
    assert_eq!(first_resume(&movie).await, Ok(12 * MINUTE));
    for (path, ticks) in [
        ("/Sessions/Playing/Stopped", 20 * MINUTE),
        ("/Sessions/Playing/Progress", 23 * MINUTE),
    ] {
        report(&movie, movie.item, &first, path, ticks).await;
        assert_eq!(first_resume(&movie).await, Ok(12 * MINUTE));
    }
    let history: Vec<(String, i64)> = sqlx::query_as(
        "SELECT state, position_ticks FROM playback_sessions WHERE user_id=$1 AND item_id=$2 ORDER BY confirmation",
    )
    .bind(movie.user)
    .bind(movie.item)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        history,
        [
            ("stopped".into(), 20 * MINUTE),
            ("stopped".into(), 12 * MINUTE)
        ]
    );
}
