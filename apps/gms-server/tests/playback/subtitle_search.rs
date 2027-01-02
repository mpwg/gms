// SPDX-License-Identifier: AGPL-3.0-or-later

//! #94. Jellyfin 12.4.0 with no subtitle search providers configured.

use super::*;

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn subtitle_management_needs_an_admin_and_never_promises_a_missing_download(pool: PgPool) {
    let mut c = Library::new(&pool, "mp4").await;
    let base = format!("/Items/{}/RemoteSearch/Subtitles", c.item.simple());
    let search = format!("{base}/eng");
    let add = format!("{base}/missing");
    let get = "/Providers/Subtitles/Subtitles/missing";
    for (method, path) in [
        ("GET", search.as_str()),
        ("GET", get),
        ("POST", add.as_str()),
    ] {
        let anonymous = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let reply = c.app.clone().oneshot(anonymous).await.unwrap();
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED, "{method} {path}");
        assert_eq!(
            c.read(method, path, None, None).await.0,
            StatusCode::FORBIDDEN
        );
    }
    c.login = Library::login(&pool, "Robin", "owner").await;
    for path in [
        &search,
        &format!("{search}?isPerfectMatch=true"),
        &format!("{base}/xyz"),
    ] {
        assert_eq!(c.get_json(path).await, json!([]));
    }
    for (path, status, key) in [
        (
            format!("{search}?isPerfectMatch=wrong"),
            StatusCode::BAD_REQUEST,
            "isPerfectMatch",
        ),
        (
            "/Items/bad/RemoteSearch/Subtitles/eng".into(),
            StatusCode::BAD_REQUEST,
            "itemId",
        ),
        (
            format!("/Items/{}/RemoteSearch/Subtitles/eng", Uuid::new_v4()),
            StatusCode::NOT_FOUND,
            "",
        ),
    ] {
        let (actual, _, data) = c.read("GET", &path, None, None).await;
        assert_eq!(actual, status);
        let problem: Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(problem["status"], status.as_u16());
        if !key.is_empty() {
            assert!(problem["errors"][key].is_array());
        }
    }
    for (method, path) in [("GET", get), ("POST", add.as_str())] {
        assert_eq!(
            c.read(method, path, None, None).await.0,
            StatusCode::NOT_FOUND
        );
    }
    assert!(external_subtitles(&c, "GET").await.is_empty());
}

// GMS provider test. A remote share can be mounted read-only. An old
// result must never import newer bytes or bind them to another title.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_discovered_subtitle_is_bound_to_the_source_and_the_previewed_bytes(pool: PgPool) {
    let mut c = Library::new(&pool, "mp4").await;
    c.login = Library::login(&pool, "Robin", "owner").await;
    let archive = tempfile::tempdir().unwrap();
    let root = archive.path().canonicalize().unwrap();
    let folder = root
        .join(c.item.simple().to_string())
        .join(c.source.simple().to_string());
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("deu.srt");
    fs::write(&path, SRT).unwrap();
    fs::write(folder.join("fra.srt"), b"invalid").unwrap();
    fs::write(folder.join("eng.vtt"), VTT).unwrap();
    std::os::unix::fs::symlink(&path, folder.join("ita.srt")).unwrap();

    c.app = c.app.layer(axum::Extension(
        gms_server::SubtitleArchive::open(&root).unwrap(),
    ));
    let base = format!("/Items/{}/RemoteSearch/Subtitles", c.item.simple());
    let search = format!("{base}/deu");
    let list = c.get_json(&search).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let first = &list[0];
    assert_eq!(first["Format"], "srt");
    assert_eq!(first["ThreeLetterISOLanguageName"], "deu");
    assert_eq!(first["ProviderName"], "Mounted archive");
    assert_eq!(first["IsHashMatch"], false);
    assert_eq!(
        c.get_json(&format!("{search}?isPerfectMatch=true")).await,
        json!([])
    );
    let english = c.get_json(&format!("{base}/eng")).await;
    assert_eq!(english[0]["Format"], "vtt");
    for lang in ["ita", "fra", "spa", "..%2F", "deu%2Fbad"] {
        assert_eq!(c.get_json(&format!("{base}/{lang}")).await, json!([]));
    }
    let id = first["Id"].as_str().unwrap();
    let preview = format!("/Providers/Subtitles/Subtitles/{id}");
    let save = format!("{base}/{id}");
    let (status, headers, bytes) = c.read("GET", &preview, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(bytes, SRT);
    let other = format!(
        "/Items/{}/RemoteSearch/Subtitles/{id}",
        Uuid::new_v4().simple()
    );
    assert_eq!(
        c.read("POST", &other, None, None).await.0,
        StatusCode::NOT_FOUND
    );
    let replaced = str::from_utf8(SRT)
        .unwrap()
        .replace("Guten Tag", "Gute Zeit");
    fs::write(&path, &replaced).unwrap();
    assert_eq!(
        c.read("POST", &save, None, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        c.read("GET", &preview, None, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert!(external_subtitles(&c, "GET").await.is_empty());
    let second = c.get_json(&search).await;
    let current = second[0]["Id"].as_str().unwrap();
    assert_ne!(id, current);
    let save = format!("{base}/{current}");
    assert_eq!(
        c.read("POST", &save, None, None).await.0,
        StatusCode::NO_CONTENT
    );
    let tracks = external_subtitles(&c, "GET").await;
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0]["Language"], "deu");
    let delivery = tracks[0]["DeliveryUrl"].as_str().unwrap();
    assert_eq!(
        c.read("GET", delivery, None, None).await.2,
        replaced.as_bytes()
    );
    assert_eq!(fs::read(path).unwrap(), replaced.as_bytes());
    assert_eq!(fs::read_dir(c.dir.path()).unwrap().count(), 1);
}
