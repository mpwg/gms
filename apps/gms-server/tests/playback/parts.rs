// SPDX-License-Identifier: AGPL-3.0-or-later

//! #92. A synthetic three-part film on Jellyfin 12.4.0 exposed one
//! movie, followed by two ordered Video objects with separate source IDs.

use super::{
    Body, Library, PgPool, Request, ServiceExt, StatusCode, TempDir, Uuid, Value, accounts, clips,
    header, json,
};
use gms_store::parts::{self, Part, Primary};

fn url(item: Uuid) -> String {
    format!("/Videos/{}/AdditionalParts", item.simple())
}

async fn checked(c: &Library, url: &str, expected: StatusCode) -> Value {
    let (status, headers, body) = c.read("GET", url, None, None).await;
    assert_eq!(status, expected, "GET {url}");
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "application/json; charset=utf-8"
    );
    serde_json::from_slice(&body).unwrap()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn additional_parts_distinguish_standalone_movies_from_missing_ones(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    let path = url(c.item);
    let empty = json!({"Items":[],"StartIndex":0,"TotalRecordCount":0});
    assert_eq!(checked(&c, &path, StatusCode::OK).await, empty);
    assert_eq!(
        checked(&c, &format!("{path}?UserId={}", c.user), StatusCode::OK).await,
        empty
    );
    let missing = checked(&c, &url(Uuid::new_v4()), StatusCode::NOT_FOUND).await;
    assert_eq!(missing["title"], "Not Found");
    for (field, uri) in [
        ("itemId", "/Videos/wrong/AdditionalParts".to_string()),
        ("userId", format!("{path}?userId=wrong")),
    ] {
        let request = Request::get(&uri).body(Body::empty()).unwrap();
        let reply = c.app.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
        let invalid = checked(&c, &uri, StatusCode::BAD_REQUEST).await;
        assert_eq!(
            invalid["errors"],
            json!({(field):["The value 'wrong' is not valid."]})
        );
    }
    assert_eq!(
        c.read("GET", &format!("{path}?UserId={}", c.admin), None, None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    accounts::set_grant(&pool, c.admin, c.user, c.library, false)
        .await
        .unwrap();
    assert_eq!(checked(&c, &path, StatusCode::NOT_FOUND).await, missing);
}

async fn beacon(pool: &PgPool) -> (Library, Vec<TempDir>, [Part; 2]) {
    let c = Library::import(
        pool,
        "Beacon (2026)",
        "Beacon (2026) - part1.mp4",
        &clips::amber_mp4(),
    )
    .await;
    let edition: Uuid =
        sqlx::query_scalar("SELECT edition_id FROM gms_active_files WHERE file_id=$1")
            .bind(c.source)
            .fetch_one(pool)
            .await
            .unwrap();
    let mut dirs = Vec::new();
    let mut parts = Vec::new();
    for suffix in ["2.mkv", "3.mp4"] {
        let content = if suffix.ends_with("mkv") {
            clips::blue_mkv()
        } else {
            clips::amber_mp4()
        };
        let (dir, file) = Library::scan_title(
            pool,
            c.admin,
            c.library,
            c.item,
            "Original",
            &format!("Beacon (2026) - part{suffix}"),
            &content,
        )
        .await;
        dirs.push(dir);
        parts.push(Part {
            file,
            name: "Beacon".into(),
        });
    }
    parts::replace(
        pool,
        c.admin,
        Primary {
            item: c.item,
            edition,
            file: c.source,
        },
        &parts,
    )
    .await
    .unwrap();
    (c, dirs, parts.try_into().unwrap())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn part_order_and_source_ids_survive_detail_negotiation_and_seek(pool: PgPool) {
    let (c, _dirs, parts) = beacon(&pool).await;
    let movie = c.get_json(&format!("/Items/{}", c.item)).await;
    assert_eq!(movie["PartCount"], 3);
    let primary = c.get_json(&c.info()).await;
    for item in [&primary, &movie] {
        assert_eq!(item["MediaSources"].as_array().unwrap().len(), 1);
        assert_eq!(item["MediaSources"][0]["Id"], c.source.simple().to_string());
    }
    let page = c.get_json(&url(c.item)).await;
    assert_eq!(page["TotalRecordCount"], 2);
    assert_eq!(page["StartIndex"], 0);
    for (index, part) in parts.iter().enumerate() {
        let id = part.file;
        let item = &page["Items"][index];
        assert_eq!(item["Name"], "Beacon");
        assert_eq!(item["Type"], "Video");
        assert_eq!(item["MediaType"], "Video");
        assert_eq!(item["Id"], id.simple().to_string());
        assert_eq!(item["MediaSources"][0]["Id"], item["Id"]);
        assert_eq!(item["RunTimeTicks"], 20_000_000);
        assert!(item.get("Path").is_none());
        assert!(item["MediaSources"][0].get("Path").is_none());
        assert_eq!(c.get_json(&url(id)).await["TotalRecordCount"], 0);
        let detail = c.get_json(&format!("/Items/{id}")).await;
        assert_eq!(detail["Id"], item["Id"]);
        assert_eq!(detail["MediaSources"], item["MediaSources"]);
        let info = c.get_json(&format!("/Items/{id}/PlaybackInfo")).await;
        assert_eq!(info["MediaSources"][0]["Id"], item["Id"]);
        let path = format!("/Videos/{id}/stream?MediaSourceId={id}");
        let (status, _, data) = c.read("GET", &path, Some("bytes=100-199"), None).await;
        let expected = if index == 0 {
            clips::blue_mkv()
        } else {
            clips::amber_mp4()
        };
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(data, &expected[100..200]);
        let wrong = format!("/Videos/{id}/stream?MediaSourceId={}", c.source);
        assert_eq!(
            c.read("GET", &wrong, None, None).await.0,
            StatusCode::NOT_FOUND
        );
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_missing_part_breaks_the_chain_and_revocation_hides_every_part(pool: PgPool) {
    let (c, _dirs, parts) = beacon(&pool).await;
    let movie = url(c.item);
    let later = parts[1].file;
    let info = format!("/Items/{later}/PlaybackInfo");
    let file = format!("/Items/{later}/File");
    let watch = format!("/Videos/{later}/stream");
    let normal = async |path: &str| c.read("GET", path, None, None).await.0;
    for path in [&info, &file, &watch] {
        assert_eq!(normal(path).await, StatusCode::OK);
    }
    let toggle = async |file, enabled| {
        sqlx::query("UPDATE media_files SET available=$2 WHERE id=$1")
            .bind(file)
            .bind(enabled)
            .execute(&pool)
            .await
            .unwrap();
    };
    toggle(parts[0].file, false).await;
    assert_eq!(c.get_json(&movie).await["TotalRecordCount"], 0);
    for path in [&info, &file, &watch] {
        assert_eq!(normal(path).await, StatusCode::NOT_FOUND);
    }
    toggle(parts[0].file, true).await;
    assert_eq!(c.get_json(&movie).await["TotalRecordCount"], 2);
    toggle(c.source, false).await;
    assert_eq!(normal(&movie).await, StatusCode::NOT_FOUND);
    assert_eq!(normal(&c.info()).await, StatusCode::NOT_FOUND);
    toggle(c.source, true).await;
    accounts::set_grant(&pool, c.admin, c.user, c.library, false)
        .await
        .unwrap();
    for path in [&movie, &info, &file, &watch] {
        assert_eq!(normal(path).await, StatusCode::NOT_FOUND);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_continuation_does_not_create_an_alternate_version_for_seerr(pool: PgPool) {
    use gms_store::{api_keys, inventory};
    let (c, _dirs, _parts) = beacon(&pool).await;
    let key = api_keys::issue(&pool, c.admin, &api_keys::MasterKey::new([92; 32]), "Seerr")
        .await
        .unwrap();
    api_keys::set_catalog_libraries(&pool, c.admin, key.id, &[c.library])
        .await
        .unwrap();
    let titles = async || inventory::details(&pool, key.id, &[c.item]).await.unwrap();
    assert_eq!(titles().await.len(), 1);
    let streams = inventory::video::sources(&pool, key.id, &[c.item])
        .await
        .unwrap();
    assert_eq!(
        streams
            .iter()
            .map(|video| video.file_id)
            .collect::<Vec<_>>(),
        [c.source]
    );
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(c.source)
        .execute(&pool)
        .await
        .unwrap();
    assert!(titles().await.is_empty());
    assert!(
        inventory::video::sources(&pool, key.id, &[c.item])
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn the_announced_part_count_matches_the_playable_prefix_under_a_bitrate_limit(pool: PgPool) {
    let (c, _dirs, parts) = beacon(&pool).await;
    let url = url(c.item);
    let detail = format!("/Items/{}", c.item);
    sqlx::query("UPDATE users SET remote_bitrate=500000 WHERE id=$1")
        .bind(c.user)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(c.get_json(&detail).await["PartCount"], 3);
    for (id, expected) in [(parts[1].file, 1), (parts[0].file, 0), (c.source, 0)] {
        sqlx::query(
            "UPDATE media_files SET duration_ns=CASE WHEN id=$1 THEN 1000000 ELSE 2000000000 END",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(c.get_json(&url).await["TotalRecordCount"], expected);
        let movie = c.get_json(&detail).await;
        if expected > 0 {
            assert_eq!(movie["PartCount"], expected + 1);
        } else {
            assert!(movie.get("PartCount").is_none());
            // A previously learned ID cannot skip a blocked opening or middle file.
            let last = parts[1].file;
            for path in [
                format!("/Items/{last}"),
                format!("/Items/{last}/PlaybackInfo"),
                format!("/Items/{last}/File"),
                format!("/Videos/{last}/stream"),
                format!("/Videos/{}/stream?MediaSourceId={last}", c.item),
                format!("/Items/{}/PlaybackInfo?MediaSourceId={last}", c.item),
            ] {
                let (status, _, _) = c.read("GET", &path, None, None).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {path}");
            }
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn later_parts_cannot_displace_a_newer_primary_from_latest(pool: PgPool) {
    use gms_store::catalog::{self, Item};
    let (c, _dirs, parts) = beacon(&pool).await;
    let other = catalog::create_item(
        &mut pool.acquire().await.unwrap(),
        c.library,
        Item::Movie,
        "River",
    )
    .await
    .unwrap();
    let (_dir, file) = Library::scan_title(
        &pool,
        c.admin,
        c.library,
        other,
        "Original",
        "River.mp4",
        &clips::amber_mp4(),
    )
    .await;
    for (id, day) in [
        (c.source, 1),
        (file, 2),
        (parts[0].file, 3),
        (parts[1].file, 4),
    ] {
        sqlx::query("UPDATE media_files SET imported_at=TIMESTAMPTZ '2026-01-01 UTC' + make_interval(days => $2) WHERE id=$1")
        .bind(id).bind(day).execute(&pool).await.unwrap();
    }
    let path = format!("/Items/Latest?ParentId={}&Limit=1", c.library);
    assert_eq!(c.get_json(&path).await[0]["Name"], "River");
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(c.source)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(c.get_json(&path).await[0]["Name"], "River");
}
