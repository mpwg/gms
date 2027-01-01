// SPDX-License-Identifier: AGPL-3.0-or-later

//! #41 T3, #43. Local tests of GetItems, GetNextUp, GetResumeItems,
//! GetItemImage and HeadItemImage from Jellyfin
//! OpenAPI 12.4.0 (https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json).
//! GMS requires a session for both methods to enforce library grants.
//! RFC 9110 §9.3.2 requires HEAD to omit the image body.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use gms_store::{
    accounts,
    catalog::{self, Item},
    posters::{self, SaveError},
    progress::{self, Event, Playback},
    sessions::{self, Device, Login},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

async fn request(
    app: &Router,
    token: Option<&str>,
    method: &str,
    path: &str,
    expected: StatusCode,
) -> (HeaderMap, Vec<u8>) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{token}""#),
        );
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "{method} {path}");
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1024).await.unwrap();
    if method == "HEAD" {
        assert!(bytes.is_empty());
    } else if expected == StatusCode::NOT_FOUND {
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({
                "status": 404,
                "title": "Not Found",
                "type": "https://tools.ietf.org/html/rfc9110#section-15.5.5"
            })
        );
    }
    (parts.headers, bytes.to_vec())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn poster_lookup_requires_a_session_before_checking_the_item(pool: PgPool) {
    let app = gms_server::router(pool).await.unwrap();
    let path = format!("/Items/{}/Images/Primary", Uuid::new_v4().simple());
    for method in ["GET", "HEAD"] {
        let (_, body) = request(&app, None, method, &path, StatusCode::UNAUTHORIZED).await;
        assert!(body.is_empty());
    }
}

// Original 1x1 gray PNG. Uncompressed DEFLATE block with scanline [0, 128]
// and Adler-32 0x00820081. PNG (3rd ed.) §§5, 11, RFCs 1950 and 1951.
fn png() -> Vec<u8> {
    let mut image = b"\x89PNG\r\n\x1a\n".to_vec();
    for chunk in [
        b"IHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0".as_slice(),
        b"IDAT\x78\x01\x01\x02\0\xfd\xff\0\x80\0\x82\0\x81",
        b"IEND",
    ] {
        let mut crc = !0_u32;
        for &byte in chunk {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ if crc & 1 == 1 { 0xedb88320 } else { 0 };
            }
        }
        image.extend(((chunk.len() - 4) as u32).to_be_bytes());
        image.extend(chunk);
        image.extend((!crc).to_be_bytes());
    }
    image
}

struct Catalog {
    app: Router,
    admin: Uuid,
    reader: Uuid,
    library: Uuid,
    movie: Uuid,
    file: Uuid,
    login: Login,
}

impl Catalog {
    async fn new(pool: &PgPool) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let admin = accounts::setup_admin(pool, "All", Uuid::new_v4().to_string())
            .await
            .unwrap();
        let password = Uuid::new_v4().to_string();
        let reader = accounts::create_user(pool, admin, "Reader", password.clone())
            .await
            .unwrap();
        let login = sessions::authenticate(
            pool,
            "Reader",
            password,
            Device {
                id: "reader",
                name: "Tablet",
            },
        )
        .await
        .unwrap();
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(kind,name) VALUES ('movies','Cinema') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        accounts::set_grant(pool, admin, reader, library, true)
            .await
            .unwrap();

        let mut db = pool.acquire().await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = catalog::register_root(&mut db, library, dir.path().to_str().unwrap())
            .await
            .unwrap();
        let movie = catalog::create_item(&mut db, library, Item::Movie, "Amber")
            .await
            .unwrap();
        let edition = catalog::edition(&mut db, movie, "Original").await.unwrap();
        let file = Uuid::new_v4();
        catalog::save_file(&mut db, library, root, file, "Amber.mp4")
            .await
            .unwrap();
        catalog::link_file(&mut db, edition, file).await.unwrap();
        Self {
            app,
            admin,
            reader,
            library,
            movie,
            file,
            login,
        }
    }

    async fn read(&self, method: &str, path: &str, status: StatusCode) -> (HeaderMap, Vec<u8>) {
        request(&self.app, Some(&self.login.token), method, path, status).await
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn catalog_validation_checks_poster_ids_after_login_and_omits_the_head_body(pool: PgPool) {
    let catalog = Catalog::new(&pool).await;
    let path = "/Items/wrong/Images/Primary";
    for method in ["GET", "HEAD"] {
        let (_, anonymous) =
            request(&catalog.app, None, method, path, StatusCode::UNAUTHORIZED).await;
        assert!(anonymous.is_empty());
        let (headers, body) = catalog.read(method, path, StatusCode::BAD_REQUEST).await;
        assert_eq!(
            headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json; charset=utf-8"),
            "{method}"
        );
        if method == "GET" {
            // Unmodified Jellyfin 12.4.0 reports the decoded path value.
            let problem: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(
                problem["type"],
                "https://tools.ietf.org/html/rfc9110#section-15.5.1"
            );
            assert_eq!(problem["title"], "One or more validation errors occurred.");
            assert_eq!(problem["status"], 400);
            assert_eq!(
                problem["errors"],
                json!({"itemId":["The value 'wrong' is not valid."]})
            );
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn poster_tag_tracks_content(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let detail = format!("/Items/{}", c.movie.simple());
    async fn read(c: &Catalog, path: &str) -> Value {
        let (_, body) = c.read("GET", path, StatusCode::OK).await;
        serde_json::from_slice(&body).unwrap()
    }
    assert!(read(&c, &detail).await["ImageTags"]["Primary"].is_null());
    let mut db = pool.acquire().await.unwrap();
    posters::save(&mut db, c.movie, &png()).await.unwrap();
    let tag = read(&c, &detail).await["ImageTags"]["Primary"].clone();
    assert_eq!(tag.as_str().unwrap_or_default().len(), 32);
    posters::save(&mut db, c.movie, &png()).await.unwrap();
    assert_eq!(
        read(&c, "/Items?recursive=true").await["Items"][0]["ImageTags"]["Primary"],
        tag
    );
    posters::save(&mut db, c.movie, &jpeg()).await.unwrap();
    let updated = read(&c, &detail).await["ImageTags"]["Primary"].clone();
    assert!(updated.is_string());
    assert_ne!(tag, updated);
}

// GetItems and GetResumeItems limit images per type and select output types
// independently of the items returned. GMS also applies this to item details.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn image_filters_control_primary_tags_without_hiding_the_item(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    posters::save(&mut pool.acquire().await.unwrap(), c.movie, &png())
        .await
        .unwrap();
    let session_id = c.login.session.id;
    let playback = Playback {
        actor: c.reader,
        session_id,
        play_session_id: progress::reserve(&pool, c.reader, session_id, c.movie)
            .await
            .unwrap(),
        item_id: c.movie,
        file_id: c.file,
    };
    assert!(
        progress::report(&pool, playback, Event::Start(Some(600_000_000)))
            .await
            .unwrap()
    );
    for (params, expect_primary) in [
        ("enableImageTypes=Primary", true),
        ("EnableImageTypes=Backdrop%2CPrimary&ImageTypeLimit=1", true),
        ("imageTypeLimit=2147483647", true),
        ("enableImages=false&enableImageTypes=Primary", false),
        ("imageTypeLimit=0", false),
        ("enableImageTypes=Backdrop", false),
    ] {
        let detail = format!("/Items/{}?{params}", c.movie);
        let list = format!("/Items?recursive=true&{params}");
        let resume = format!("/UserItems/Resume?{params}");
        for path in [list, detail, resume] {
            let (_, body) = c.read("GET", &path, StatusCode::OK).await;
            let result: Value = serde_json::from_slice(&body).unwrap();
            let item = result.get("Items").map_or(&result, |items| &items[0]);
            assert_eq!(item["Id"], c.movie.simple().to_string(), "{path}");
            if expect_primary {
                assert!(item["ImageTags"]["Primary"].is_string(), "{path}");
            } else {
                assert!(item.get("ImageTags").is_none(), "{path}");
            }
        }
    }
    accounts::set_grant(&pool, c.admin, c.reader, c.library, false)
        .await
        .unwrap();
    let (_, bytes) = c
        .read(
            "GET",
            "/UserItems/Resume?enableUserData=false&enableImageTypes=Primary",
            StatusCode::OK,
        )
        .await;
    let denied: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(denied["TotalRecordCount"], 0);
    assert!(denied["Items"].as_array().unwrap().is_empty());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn image_type_limits_must_fit_a_nonnegative_int32(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    for path in ["/Items", "/Shows/NextUp", "/UserItems/Resume"] {
        for params in ["imageTypeLimit=-1", "ImageTypeLimit=2147483648"] {
            c.read("GET", &format!("{path}?{params}"), StatusCode::BAD_REQUEST)
                .await;
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn original_poster_follows_the_movie_grant_for_both_methods(pool: PgPool) {
    let catalog = Catalog::new(&pool).await;
    let item = format!("/Items/{}", catalog.movie.simple());
    let path = format!("{item}/Images/Primary");
    let missing = format!("/Items/{}", Uuid::new_v4().simple());
    let no_image = format!("{missing}/Images/Primary");
    let image = png();

    catalog.read("GET", &path, StatusCode::NOT_FOUND).await;
    posters::save(&mut pool.acquire().await.unwrap(), catalog.movie, &image)
        .await
        .unwrap();
    let (headers, body) = catalog.read("GET", &path, StatusCode::OK).await;
    assert_eq!(body, image);
    assert_eq!(headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(headers[header::CONTENT_LENGTH], image.len().to_string());
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let (head, _) = catalog.read("HEAD", &path, StatusCode::OK).await;
    assert_eq!(head, headers);

    let (_, details) = catalog.read("GET", &item, StatusCode::OK).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&details).unwrap()["Name"],
        "Amber"
    );
    accounts::set_grant(&pool, catalog.admin, catalog.reader, catalog.library, false)
        .await
        .unwrap();
    for (method, denied, absent) in [
        ("GET", &item, &missing),
        ("GET", &path, &no_image),
        ("HEAD", &path, &no_image),
    ] {
        let expected = catalog.read(method, absent, StatusCode::NOT_FOUND).await;
        assert_eq!(
            catalog.read(method, denied, StatusCode::NOT_FOUND).await,
            expected
        );
    }
}

// Original grayscale baseline JPEG, 1x1 with all coefficients zero.
// ITU-T T.81 Annexes B, C, F. One-bit codes for DC category 0 and EOB.
fn jpeg() -> Vec<u8> {
    let mut image = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
    image.extend([1; 64]);
    image.extend([0xff, 0xc0, 0, 11, 8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
    image.extend([0xff, 0xc4, 0, 38]);
    for table in [0, 0x10] {
        image.extend([table, 1]);
        image.extend([0; 16]);
    }
    image.extend([0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0, 0x3f, 0xff, 0xd9]);
    image
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_images_cannot_replace_the_last_usable_poster(pool: PgPool) {
    let catalog = Catalog::new(&pool).await;
    let item = catalog.movie;
    let path = format!("/Items/{item}/Images/Primary");
    let mut db = pool.acquire().await.unwrap();
    let original = jpeg();
    posters::save(&mut db, item, &png()).await.unwrap();
    posters::save(&mut db, item, &original).await.unwrap();

    let mut huge = png();
    huge[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
    let mut invalid_depth = png();
    invalid_depth[24] = 0;
    let mut invalid_frame = jpeg();
    invalid_frame[76..78].copy_from_slice(&0_u16.to_be_bytes());
    let mut broken_segment = jpeg();
    broken_segment[4..6].copy_from_slice(&u16::MAX.to_be_bytes());
    let mut oversized = original.clone();
    oversized.resize(8 * 1024 * 1024, 0);
    oversized.extend([0xff, 0xd9]);
    for invalid in [
        b"<svg/>".as_slice(),
        &[],
        &png()[..33],
        &original[..10],
        &huge,
        &invalid_depth,
        &invalid_frame,
        &broken_segment,
        &oversized,
    ] {
        assert!(matches!(
            posters::save(&mut db, item, invalid).await,
            Err(SaveError::Invalid)
        ));
    }
    drop(db);
    let (headers, body) = catalog.read("GET", &path, StatusCode::OK).await;
    assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(body, original);
    let (head, _) = catalog.read("HEAD", &path, StatusCode::OK).await;
    assert_eq!(head, headers);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_the_primary_of_an_available_movie_can_be_read(pool: PgPool) {
    let catalog = Catalog::new(&pool).await;
    let item = catalog.movie;
    let path = format!("/Items/{item}/Images/Primary");
    posters::save(&mut pool.acquire().await.unwrap(), item, &png())
        .await
        .unwrap();
    for method in ["GET", "HEAD"] {
        catalog
            .read(
                method,
                &format!("/Items/{item}/Images/Backdrop"),
                StatusCode::NOT_FOUND,
            )
            .await;
        catalog
            .read(
                method,
                "/Items/invalid/Images/Primary",
                StatusCode::BAD_REQUEST,
            )
            .await;
        catalog.read(method, &path, StatusCode::OK).await;
    }
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(catalog.file)
        .execute(&pool)
        .await
        .unwrap();
    for method in ["GET", "HEAD"] {
        catalog.read(method, &path, StatusCode::NOT_FOUND).await;
    }
}
