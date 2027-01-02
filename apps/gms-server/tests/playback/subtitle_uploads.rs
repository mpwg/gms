// SPDX-License-Identifier: AGPL-3.0-or-later

//! #94. Jellyfin 12.4.0 UploadSubtitle and DeleteSubtitle, with separate
//! storage. The library mount and the sibling subtitles belong to others.

use super::*;
use base64ct::{Base64, Encoding};

fn dto() -> Value {
    json!({"Language":"ita","Format":"srt","Data":Base64::encode_string(SRT),
           "IsForced":true,"IsHearingImpaired":true})
}

async fn admin(pool: &PgPool, c: &mut Library) -> Login {
    std::mem::replace(&mut c.login, Library::login(pool, "Robin", "owner").await)
}

async fn remove(c: &Library, url: &str, status: StatusCode) {
    assert_eq!(c.read("DELETE", url, None, None).await.0, status, "{url}");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_the_uploaded_edition_track_can_be_deleted(pool: PgPool) {
    let mut c = Library::new(&pool, "mp4").await;
    let sibling = c.dir.path().join("amber.en.srt");
    let other = b"1\n00:00:00,000 --> 00:00:01,000\nHello\n\n";
    fs::write(&sibling, other).unwrap();
    let url = format!("/Videos/{}/Subtitles", c.item.simple());
    let before = external_subtitles(&c, "GET").await;
    assert_eq!(before.len(), 1);
    let sibling_index = before[0]["Index"].as_i64().unwrap();
    let viewer = admin(&pool, &mut c).await;
    let (status, _, data) = c.read("POST", &url, None, Some(dto())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(data.is_empty());
    let owner = std::mem::replace(&mut c.login, viewer);
    let after = external_subtitles(&c, "GET").await;
    assert_eq!(after.len(), 2);
    assert_eq!(before[0], after[0]);
    let track = &after[1];
    let index = track["Index"].as_i64().unwrap();
    assert!(index > sibling_index);
    assert_eq!(track["Language"], "ita");
    assert_eq!(track["IsForced"], true);
    assert_eq!(track["IsHearingImpaired"], true);
    assert_eq!(track["IsDefault"], false);
    assert_eq!(track["Codec"], "subrip");
    let source = track["DeliveryUrl"].as_str().unwrap();
    let sibling_url = before[0]["DeliveryUrl"].as_str().unwrap();
    let delete = format!("{url}/{index}");
    remove(&c, &delete, StatusCode::FORBIDDEN).await;
    assert_eq!(c.read("GET", source, None, None).await.2, SRT);
    let (status, headers, data) = c.read("HEAD", source, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_LENGTH], SRT.len().to_string());
    assert!(data.is_empty());
    let converted = source.replace(".srt", ".vtt");
    assert_eq!(
        c.read("GET", &converted, None, None).await.2,
        b"WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nGuten Tag"
    );
    assert_eq!(c.read("GET", sibling_url, None, None).await.2, other);

    accounts::set_grant(&pool, c.admin, c.user, c.library, false)
        .await
        .unwrap();
    missing_subtitle(&c, source).await;
    missing_subtitle(&c, &converted).await;
    c.login = owner;
    remove(&c, &format!("{url}/{sibling_index}"), StatusCode::NOT_FOUND).await;
    remove(&c, &delete, StatusCode::NO_CONTENT).await;
    remove(&c, &delete, StatusCode::NOT_FOUND).await;
    missing_subtitle(&c, source).await;
    assert_eq!(external_subtitles(&c, "GET").await, before);
    assert_eq!(fs::read(&sibling).unwrap(), other);
    assert_eq!(
        fs::read(c.dir.path().join("amber.mp4")).unwrap(),
        original("mp4")
    );
    assert_eq!(fs::read_dir(c.dir.path()).unwrap().count(), 2);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upload_rejects_bad_documents_and_unclear_cuts(pool: PgPool) {
    let mut c = Library::new(&pool, "mkv").await;
    let url = format!("/Videos/{}/Subtitles", c.item.simple());
    for req in [Request::post(&url), Request::delete(format!("{url}/1"))] {
        let response = c
            .app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        c.read("POST", &url, None, Some(dto())).await.0,
        StatusCode::FORBIDDEN
    );
    admin(&pool, &mut c).await;
    assert_eq!(
        c.read("POST", &url, None, None).await.0,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let (status, _, bytes) = c.read("POST", &url, None, Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let problem: Value = serde_json::from_slice(&bytes).unwrap();
    for field in ["Format", "Language", "Data"] {
        assert!(problem["errors"][field].is_array());
    }
    for (field, bad) in [
        ("Format", "sup"),
        ("Language", "../fr"),
        ("Data", "wrong!"),
        ("Data", "bm90IHNydA=="),
        ("Extra", "unsupported"),
    ] {
        let mut body = dto();
        body[field] = json!(bad);
        assert_eq!(
            c.read("POST", &url, None, Some(body)).await.0,
            StatusCode::BAD_REQUEST,
            "{field}"
        );
    }
    assert!(external_subtitles(&c, "GET").await.is_empty());
    let missing = format!("/Videos/{}/Subtitles", Uuid::new_v4().simple());
    assert_eq!(
        c.read("POST", &missing, None, Some(dto())).await.0,
        StatusCode::NOT_FOUND
    );
    let (_dir, _other) = Library::scan_title(
        &pool,
        c.admin,
        c.library,
        c.item,
        "Edition",
        "edition.mkv",
        &original("mkv"),
    )
    .await;
    assert_eq!(
        c.read("POST", &url, None, Some(dto())).await.0,
        StatusCode::BAD_REQUEST
    );
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM subtitle_uploads")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(total, 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upload_follows_the_original_scan_identity(pool: PgPool) {
    let mut c = Library::new(&pool, "mp4").await;
    admin(&pool, &mut c).await;
    let url = format!("/Videos/{}/Subtitles", c.item.simple());
    fs::write(c.dir.path().join("amber.mp4"), b"replaced").unwrap();
    assert_eq!(
        c.read("POST", &url, None, Some(dto())).await.0,
        StatusCode::NOT_FOUND
    );
}
