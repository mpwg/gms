// SPDX-License-Identifier: AGPL-3.0-or-later

//! Server settings and isolated manual integration checks.

use super::{Library, PgPool, StatusCode, get, header, sign_in, submit, web};
use axum::{Extension, Json, Router, routing::get as route};
use gms_server::{Managers, Oidc};
use gms_store::{
    api_keys::MasterKey,
    managed::{self, Service},
};
use serde_json::json;
use std::{fs, sync::Arc};
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpSocket},
};
use uuid::Uuid;

const SERVER: &str = "/admin/server";

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn one_unreachable_manager_leaves_the_other_connected_without_exposing_credentials(
    pool: PgPool,
) {
    let movie = Library::new(&pool, "mp4").await;
    let shows: Uuid = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Television','shows') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let radarr = managed::register(&pool, movie.admin, movie.library, Service::Radarr)
        .await
        .unwrap();
    let sonarr = managed::register(&pool, movie.admin, shows, Service::Sonarr)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let secret = dir.path().join("api-key");
    fs::write(&secret, "manager-fixture-confidential").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let online = listener.local_addr().unwrap();
    let offline = TcpSocket::new_v4().unwrap();
    offline.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let offline_addr = offline.local_addr().unwrap();
    let endpoint = Router::new().route(
        "/api/v3/system/status",
        route(|| async { Json(json!({"appName":"Radarr","instanceName":"do-not-render"})) }),
    );
    let job = tokio::spawn(async move { axum::serve(listener, endpoint).await.unwrap() });
    let settings = dir.path().join("settings.json");
    let row = |id, instance, addr| json!({"instance":instance,"operator":movie.admin,"keyId":id,"origin":format!("http://{addr}"),"apiKeyFile":secret});
    fs::write(
        &settings,
        json!([row(1, radarr, online), row(2, sonarr, offline_addr)]).to_string(),
    )
    .unwrap();
    let app = web(&movie)
        .layer(Extension(Arc::new(MasterKey::new([42; 32]))))
        .layer(Extension(Managers::start(&pool, &settings).unwrap()));
    let cookie = sign_in(&app).await;
    let page = get(&app, SERVER, &cookie).await;
    assert!(page.html.contains("href=\"/admin/server/keys\""));
    assert_eq!(page.html.matches("Not checked").count(), 2);
    for instance in [radarr, sonarr] {
        let path = format!("{SERVER}/managers/{instance}/check");
        let reply = submit(&app, &cookie, &page, &path, "").await;
        assert_eq!(reply.status, StatusCode::SEE_OTHER);
        assert_eq!(reply.headers[header::LOCATION], SERVER);
    }
    let html = get(&app, SERVER, &cookie).await.html;
    for (instance, name, expected) in [
        (radarr, "Radarr", "Connected"),
        (sonarr, "Sonarr", "Connection failed"),
    ] {
        let row = html
            .split("<li>")
            .filter_map(|row| row.split_once("</li>").map(|(entry, _)| entry))
            .find(|item| item.contains(&format!("/{instance}/check")))
            .unwrap();
        assert!(row.contains(name) && row.contains(expected));
    }
    for value in [
        "manager-fixture-confidential",
        "do-not-render",
        dir.path().to_str().unwrap(),
        "127.0.0.1",
    ] {
        assert!(!html.contains(value));
    }
    assert_eq!(
        movie
            .read("GET", &movie.url(".mp4"), Some("bytes=1-3"), None)
            .await
            .0,
        StatusCode::PARTIAL_CONTENT
    );
    job.abort();
}

const VIDEO: &str = "/admin/server/video";
const REFRESH: &str = "/admin/server/refresh";
const OIDC_CHECK: &str = "/admin/server/oidc/check";

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn disabled_oidc_explains_configuration_without_offering_a_check(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let page = get(&app, SERVER, &cookie).await;
    for requirement in [
        "OpenID Connect",
        "GMS_OIDC_FILE",
        "HTTPS",
        "GMS_PUBLIC_ORIGIN",
    ] {
        assert!(page.html.contains(requirement), "missing {requirement}");
    }
    assert!(!page.html.contains(OIDC_CHECK));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_an_explicit_admin_check_contacts_oidc_and_reports_a_private_failure(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = tempfile::NamedTempFile::new().unwrap();
    serde_json::to_writer(
        &config,
        &json!({
            "issuer": format!("https://{addr}/private-realm"),
            "client_id": "private-client",
            "client_secret": "private-secret"
        }),
    )
    .unwrap();
    // Close each connection as soon as the TLS handshake starts.
    let (tx, mut attempts) = tokio::sync::mpsc::unbounded_channel();
    let provider = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tx.send(stream.read_u8().await.unwrap()).unwrap();
        }
    });
    let oidc = Oidc::from_file(config.path(), &super::ORIGIN.parse().unwrap()).unwrap();
    let app = web(&movie).layer(Extension(oidc));
    let cookie = sign_in(&app).await;
    let page = get(&app, SERVER, &cookie).await;
    assert!(page.html.contains("No manual check since startup"));
    assert_eq!(
        submit(&app, "", &page, OIDC_CHECK, "").await.status,
        StatusCode::FORBIDDEN
    );
    let forged = super::send(
        &app,
        OIDC_CHECK,
        &cookie,
        super::ORIGIN,
        Some(format!("proof={}", page.proof_for(VIDEO))),
    )
    .await;
    assert_eq!(forged.status, StatusCode::FORBIDDEN);
    // A form opened before the provider was disabled cannot run a check.
    let stale = submit(&web(&movie), &cookie, &page, OIDC_CHECK, "").await;
    assert_eq!(stale.status, StatusCode::NOT_FOUND);
    assert_eq!(
        submit(&app, &cookie, &page, REFRESH, "minutes=37")
            .await
            .status,
        StatusCode::SEE_OTHER
    );
    assert!(attempts.is_empty());

    let result = submit(&app, &cookie, &page, OIDC_CHECK, "").await;
    assert_eq!(result.status, StatusCode::SEE_OTHER);
    assert_eq!(result.headers[header::LOCATION], SERVER);
    assert_eq!(attempts.try_recv(), Ok(0x16)); // TLS handshake record
    let after = get(&app, SERVER, &sign_in(&app).await).await;
    assert!(after.html.contains("Last manual check failed"));
    assert!(after.html.contains(r#"name="minutes" value="37""#));
    assert!(attempts.is_empty());
    for private in [
        "127.0.0.1",
        "private-realm",
        "private-client",
        "private-secret",
        config.path().to_str().unwrap(),
        "OIDC request failed",
    ] {
        assert!(!page.html.contains(private) && !after.html.contains(private));
    }
    provider.abort();
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn video_permission_survives_a_stopped_worker_and_direct_play_never_contacts_it(
    pool: PgPool,
) {
    let mut movie = Library::new(&pool, "mp4").await;
    let root = movie.dir.path().canonicalize().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("worker.sock");
    movie.app = movie
        .app
        .layer(Extension(gms_server::Hls::new(root, path.clone())));
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let initial = get(&app, SERVER, &cookie).await;
    assert!(initial.html.contains(r#"value="off" selected"#));
    assert!(
        initial.html.contains("Hardware acceleration") && initial.html.contains("Video capacity")
    );
    assert!(!initial.html.contains("href=\"/admin/server/keys\""));
    for (permission, state) in [("on", "Unavailable"), ("off", "Disabled")] {
        let saved = submit(
            &app,
            &cookie,
            &initial,
            VIDEO,
            &format!("video={permission}"),
        )
        .await;
        assert_eq!(saved.status, StatusCode::SEE_OTHER);
        assert_eq!(saved.headers[header::LOCATION], SERVER);
        let page = get(&app, SERVER, &cookie).await;
        assert!(
            page.html
                .contains(&format!("value=\"{permission}\" selected"))
        );
        assert!(
            page.html
                .contains(&format!("<dt>Video transcoding</dt><dd>{state}</dd>"))
        );
        assert!(
            page.html
                .contains("<dt>HLS worker</dt><dd>Unavailable</dd>")
        );
        let info = movie.get_json(&movie.info()).await;
        assert_eq!(info["MediaSources"][0]["SupportsTranscoding"], false);
    }
    let socket = std::os::unix::net::UnixListener::bind(path).unwrap();
    socket.set_nonblocking(true).unwrap();
    let info = movie.get_json(&movie.info()).await;
    assert_eq!(info["MediaSources"][0]["SupportsDirectPlay"], true);
    let (status, _, bytes) = movie.read("GET", &movie.url(".mp4"), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, super::super::original("mp4"));
    assert_eq!(
        socket.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_schedules_and_forged_edits_keep_both_settings_intact(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let initial = get(&app, SERVER, &cookie).await;
    assert!(initial.html.contains(r#"name="minutes" value="15""#));
    assert_eq!(
        submit(&app, &cookie, &initial, VIDEO, "video=on")
            .await
            .status,
        StatusCode::SEE_OTHER
    );
    for value in ["", "1440", "1", "47"] {
        let saved = submit(
            &app,
            &cookie,
            &initial,
            REFRESH,
            &format!("minutes={value}"),
        )
        .await;
        assert_eq!(saved.status, StatusCode::SEE_OTHER);
        let page = get(&app, SERVER, &cookie).await;
        assert!(
            page.html
                .contains(&format!("name=\"minutes\" value=\"{value}\""))
        );
        assert!(page.html.contains(r#"value="on" selected"#));
    }
    for (url, form) in [
        (REFRESH, "minutes=1441"),
        (REFRESH, "minutes=0"),
        (REFRESH, "minutes=1.5"),
        (REFRESH, "minutes=6&video=off"),
        (VIDEO, "video=other"),
    ] {
        assert_eq!(
            submit(&app, &cookie, &initial, url, form).await.status,
            StatusCode::BAD_REQUEST
        );
    }
    let forged = super::send(
        &app,
        REFRESH,
        &cookie,
        super::ORIGIN,
        Some(format!("proof={}&minutes=17", initial.proof_for(VIDEO))),
    )
    .await;
    assert_eq!(forged.status, StatusCode::FORBIDDEN);
    let page = get(&app, SERVER, &cookie).await;
    assert!(page.html.contains(r#"name="minutes" value="47""#));
    assert!(page.html.contains(r#"value="on" selected"#));
}
