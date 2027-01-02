// SPDX-License-Identifier: AGPL-3.0-or-later

//! #41 T3, #43, #52. Local tests of GetItems, GetNextUp, GetResumeItems,
//! GetItemImage and HeadItemImage from Jellyfin
//! OpenAPI 12.4.0 (https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json).
//! GMS requires a session for both methods to enforce library grants.
//! RFC 9110 §9.3.2 requires HEAD to omit the image body.

#[path = "posters/edit.rs"]
mod edit;
#[path = "support/images.rs"]
mod images;
#[path = "posters/query.rs"]
mod query;
#[path = "posters/variants.rs"]
mod variants;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use gms_store::{
    accounts,
    artwork::{
        self,
        Kind::{Backdrop, Primary},
        Provider::{Fanart, Tmdb, Tvdb},
    },
    catalog::{self, Item},
    metadata::{self, Field, Translation},
    posters::{self, SaveError},
    progress::{self, Event, Playback},
    sessions::{self, Device, Login},
};
use images::{gray, jpeg, png};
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
    let route = path.split('?').next().unwrap();
    assert_eq!(response.status(), expected, "{method} {route}");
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

struct Catalog {
    app: Router,
    admin: Uuid,
    admin_password: String,
    reader: Uuid,
    library: Uuid,
    movie: Uuid,
    file: Uuid,
    login: Login,
}

impl Catalog {
    async fn new(pool: &PgPool) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let admin_password = Uuid::new_v4().to_string();
        let admin = accounts::setup_admin(pool, "All", admin_password.clone())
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
            admin_password,
            reader,
            library,
            movie,
            file,
            login,
        }
    }

    async fn admin_token(&self, pool: &PgPool) -> String {
        sessions::authenticate(
            pool,
            "All",
            self.admin_password.clone(),
            Device {
                id: "owner",
                name: "Catalog editor",
            },
        )
        .await
        .unwrap()
        .token
    }

    async fn read(&self, method: &str, path: &str, status: StatusCode) -> (HeaderMap, Vec<u8>) {
        request(&self.app, Some(&self.login.token), method, path, status).await
    }

    async fn json(&self, path: &str) -> Value {
        let (_, body) = self.read("GET", path, StatusCode::OK).await;
        serde_json::from_slice(&body).unwrap()
    }

    async fn refresh(&self, pool: &PgPool, poster: u8, backdrop: u8) {
        for (kind, asset, pixel) in [
            (Primary, "poster", poster),
            (Backdrop, "landscape", backdrop),
        ] {
            artwork::ingest(
                pool,
                self.admin,
                self.movie,
                kind,
                Tmdb,
                asset,
                &gray(pixel),
            )
            .await
            .unwrap();
        }
    }

    async fn image(&self, kind: &str, expected: &[u8]) {
        for suffix in ["", "/0"] {
            let path = format!("/Items/{}/Images/{kind}{suffix}", self.movie);
            let (headers, body) = self.read("GET", &path, StatusCode::OK).await;
            assert_eq!(body, expected, "{path}");
            assert_eq!(headers[header::CONTENT_TYPE], "image/png");
            assert_eq!(headers[header::CONTENT_LENGTH], expected.len().to_string());
            assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
            assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            let (head, _) = self.read("HEAD", &path, StatusCode::OK).await;
            assert_eq!(head, headers);
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t1_independent_text_and_image_sources_produce_separate_filterable_tags(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    metadata::configure(
        &pool,
        c.admin,
        c.library,
        "en",
        &[],
        &[metadata::Provider::Tmdb, metadata::Provider::Tvdb],
    )
    .await
    .unwrap();
    for (provider, value) in [
        (metadata::Provider::Tmdb, "Beacon"),
        (metadata::Provider::Tvdb, "Lighthouse"),
    ] {
        metadata::ingest(
            &pool,
            c.admin,
            c.movie,
            provider,
            &[Translation {
                field: Field::Title,
                language: "en",
                value,
            }],
        )
        .await
        .unwrap();
    }
    artwork::configure(&pool, c.admin, c.library, &[Fanart, Tvdb, Tmdb])
        .await
        .unwrap();
    for (kind, provider, asset, pixel) in [
        (Primary, Tvdb, "cover", 10),
        (Primary, Tmdb, "poster", 20),
        (Backdrop, Fanart, "sky", 30),
        (Backdrop, Tvdb, "sea", 40),
    ] {
        artwork::ingest(&pool, c.admin, c.movie, kind, provider, asset, &gray(pixel))
            .await
            .unwrap();
    }
    let response = c.json("/Search/Hints?searchTerm=Beacon").await;
    let hint = &response["SearchHints"][0];
    assert_eq!(hint["BackdropImageItemId"], c.movie.simple().to_string());
    c.image("Backdrop", &gray(30)).await;
    c.image("Primary", &gray(10)).await;
    for kind in ["Backdrop", "Primary"] {
        for method in ["GET", "HEAD"] {
            c.read(
                method,
                &format!("/Items/{}/Images/{kind}/1", c.movie),
                StatusCode::NOT_FOUND,
            )
            .await;
        }
    }
    let detail = format!("/Items/{}", c.movie);
    let item = c.json(&detail).await;
    assert_eq!(item["Name"], "Beacon");
    let primary = &item["ImageTags"]["Primary"];
    let backdrop = &item["BackdropImageTags"][0];
    for tag in [primary, backdrop] {
        assert_eq!(tag.as_str().unwrap().len(), 32);
    }
    assert_ne!(primary, backdrop);
    assert_eq!(hint["PrimaryImageTag"], *primary);
    assert_eq!(hint["BackdropImageTag"], *backdrop);
    let no_images = c
        .json("/Search/Hints?searchTerm=Beacon&EnableImages=false")
        .await;
    for field in ["PrimaryImageTag", "BackdropImageTag", "BackdropImageItemId"] {
        assert!(no_images["SearchHints"][0].get(field).is_none());
    }
    for (params, poster, background) in [
        ("Recursive=true", true, true),
        ("EnableImages=false", false, false),
        ("EnableImageTypes=Primary", true, false),
        ("EnableImageTypes=Backdrop", false, true),
        (
            "EnableImageTypes=Primary,Backdrop&ImageTypeLimit=1",
            true,
            true,
        ),
        ("ImageTypeLimit=0", false, false),
    ] {
        for path in [format!("{detail}?{params}"), format!("/Items?{params}")] {
            let result = c.json(&path).await;
            let row = result.get("Items").map_or(&result, |items| &items[0]);
            assert_eq!(row["Id"], c.movie.simple().to_string(), "{path}");
            assert_eq!(
                row.get("ImageTags"),
                poster.then(|| json!({"Primary":primary})).as_ref(),
                "{path}"
            );
            assert_eq!(
                row.get("BackdropImageTags"),
                background.then(|| json!([backdrop])).as_ref(),
                "{path}"
            );
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t2_refresh_and_restart_preserve_only_the_manual_poster_and_english_title(pool: PgPool) {
    let mut c = Catalog::new(&pool).await;
    let detail = format!("/Items/{}", c.movie);
    metadata::configure(
        &pool,
        c.admin,
        c.library,
        "de",
        &["en"],
        &[metadata::Provider::Tmdb],
    )
    .await
    .unwrap();
    let title = |value| Translation {
        language: "en",
        field: Field::Title,
        value,
    };
    let description = |value| Translation {
        language: "de",
        field: Field::Overview,
        value,
    };
    metadata::ingest(
        &pool,
        c.admin,
        c.movie,
        metadata::Provider::Tmdb,
        &[title("Amber"), description("Am Ufer.")],
    )
    .await
    .unwrap();
    c.refresh(&pool, 10, 20).await;
    artwork::select(&pool, c.admin, c.movie, Primary, &gray(77))
        .await
        .unwrap();
    metadata::correct(&pool, c.admin, c.movie, title("The Amber Coast"))
        .await
        .unwrap();
    let before = c.json(&detail).await;
    assert_eq!(before["Name"], "The Amber Coast");
    assert_eq!(before["Overview"], "Am Ufer.");
    assert!(before["ImageTags"]["Primary"].is_string());
    assert!(before["BackdropImageTags"][0].is_string());
    c.image("Primary", &gray(77)).await;
    c.image("Backdrop", &gray(20)).await;

    metadata::ingest(
        &pool,
        c.admin,
        c.movie,
        metadata::Provider::Tmdb,
        &[title("Updated"), description("Am Meer.")],
    )
    .await
    .unwrap();
    c.refresh(&pool, 30, 40).await;
    c.app = gms_server::router(pool.clone()).await.unwrap();
    let after = c.json(&detail).await;
    assert_eq!(after["Id"], before["Id"]);
    assert_eq!(after["Name"], before["Name"]);
    assert_eq!(after["Overview"], "Am Meer.");
    assert_eq!(
        after["ImageTags"]["Primary"],
        before["ImageTags"]["Primary"]
    );
    assert!(after["BackdropImageTags"][0].is_string());
    assert_ne!(
        after["BackdropImageTags"][0],
        before["BackdropImageTags"][0]
    );
    c.image("Primary", &gray(77)).await;
    c.image("Backdrop", &gray(40)).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t3_bad_refresh_keeps_both_images_and_revocation_hides_them(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    c.refresh(&pool, 11, 22).await;
    let path = format!("/Items/{}", c.movie);
    let before = c.json(&path).await;
    assert!(before["ImageTags"]["Primary"].is_string());
    assert!(before["BackdropImageTags"][0].is_string());
    for kind in [Primary, Backdrop] {
        assert_eq!(
            artwork::ingest(&pool, c.admin, c.movie, kind, Tmdb, "broken", &png()[..33]).await,
            Err(artwork::Error::Invalid)
        );
    }
    let after = c.json(&path).await;
    assert_eq!(after["ImageTags"], before["ImageTags"]);
    assert_eq!(after["BackdropImageTags"], before["BackdropImageTags"]);
    c.image("Primary", &gray(11)).await;
    c.image("Backdrop", &gray(22)).await;
    accounts::set_grant(&pool, c.admin, c.reader, c.library, false)
        .await
        .unwrap();
    c.read("GET", &path, StatusCode::NOT_FOUND).await;
    assert_eq!(c.json("/Items?Recursive=true").await["Items"], json!([]));
    for kind in ["Primary", "Backdrop"] {
        for method in ["GET", "HEAD"] {
            for suffix in ["", "/0"] {
                c.read(
                    method,
                    &format!("{path}/Images/{kind}{suffix}"),
                    StatusCode::NOT_FOUND,
                )
                .await;
            }
        }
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

// Synthetic TMDB v3, TheTVDB v4 and Fanart.tv v3.2 responses. Metadata
// and image hosts use different requests. No provider keys are needed.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn provider_lists_fetch_only_the_requested_image_and_preserve_it_on_outage(pool: PgPool) {
    use gms_server::providers::{Error, Request as Fetch, Unavailable, refresh_image};
    use gms_store::catalog::{ExternalId, ItemKind};
    let c = Catalog::new(&pool).await;
    for (source, value) in [("tmdb", "41"), ("tvdb", "42")] {
        catalog::save_external_id(
            &mut pool.acquire().await.unwrap(),
            c.movie,
            ExternalId {
                source,
                instance: "import",
                kind: ItemKind::Movie,
                value,
            },
        )
        .await
        .unwrap();
    }
    let response = async |request| {
        let data=match request {
            Fetch::Tmdb(path) if path=="/3/movie/41/images" => br#"{"id":41,"posters":[
                {"file_path":"/english.jpg","iso_639_1":"en"},{"file_path":"/cover.jpg","iso_639_1":"de"}
            ],"backdrops":[]}"#.to_vec(),
            Fetch::Fanart(path) if path=="/v3.2/movies/41" => br#"{"tmdb_id":"41","movieposter":[
                {"id":"3","url":"https://assets.fanart.tv/fanart/movies/41/movieposter/cover.jpg","lang":"00"}
            ]}"#.to_vec(),
            Fetch::Tvdb(path) if path=="/v4/artwork/types" => br#"{"status":"success","data":[{"id":63,"recordType":"movie","name":"Background"}]}"#.to_vec(),
            Fetch::Tvdb(path) if path=="/v4/movies/42/extended" => br#"{"status":"success","data":{"id":42,"artworks":[
                {"type":63,"id":5,"image":"https://artworks.thetvdb.com/banners/v4/movie/42/backgrounds/sky.jpg","includesText":false}
            ]}}"#.to_vec(),
            Fetch::TmdbImage(path) if path=="/t/p/original/cover.jpg" => gray(33),
            Fetch::TvdbImage(path) if path=="/banners/v4/movie/42/backgrounds/sky.jpg" => gray(44),
            Fetch::FanartImage(path) if path=="/fanart/movies/41/movieposter/cover.jpg" => gray(55),
            other => panic!("unexpected fetch {other:?}"),
        };
        Ok(data)
    };
    artwork::configure(&pool, c.admin, c.library, &[Fanart, Tvdb, Tmdb])
        .await
        .unwrap();
    for (provider, kind, name, pixel) in [
        (Tmdb, Primary, "Primary", 33),
        (Tvdb, Backdrop, "Backdrop", 44),
        (Fanart, Primary, "Primary", 55),
    ] {
        refresh_image(
            &pool,
            c.admin,
            c.movie,
            provider,
            kind,
            Some("de"),
            response,
        )
        .await
        .unwrap();
        c.image(name, &gray(pixel)).await;
    }
    let item = format!("/Items/{}", c.movie);
    let initial = c.json(&item).await;
    let missing = refresh_image(&pool, c.admin, c.movie, Tmdb, Backdrop, None, response).await;
    assert_eq!(missing, Err(Error::Missing));
    for (provider, kind) in [(Tvdb, Backdrop), (Fanart, Primary)] {
        let failed = refresh_image(
            &pool,
            c.admin,
            c.movie,
            provider,
            kind,
            None,
            async |request| match request {
                Fetch::TvdbImage(_) | Fetch::FanartImage(_) => Err(Unavailable),
                other => response(other).await,
            },
        )
        .await;
        assert_eq!(failed, Err(Error::Unavailable));
    }
    assert_eq!(c.json(&item).await, initial);
    c.image("Primary", &gray(55)).await;
    c.image("Backdrop", &gray(44)).await;
}

// #90 T2. Jellyfin 12.4.0 reports the original dimensions, length and
// tag. Primary has no image index. Backdrop starts at zero.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn image_info_tracks_the_visible_selection_and_never_reveals_storage_paths(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let path = format!("/Items/{}/Images", c.movie);
    assert_eq!(c.json(&path).await, json!([]));
    let panel = images::panel(16, 8, 90);
    artwork::ingest(
        &pool,
        c.admin,
        c.movie,
        Primary,
        Tmdb,
        "/external.png",
        &panel,
    )
    .await
    .unwrap();
    artwork::select(&pool, c.admin, c.movie, Backdrop, &jpeg())
        .await
        .unwrap();
    let item = c.json(&format!("/Items/{}", c.movie)).await;
    let info = c.json(&path).await;
    assert_eq!(
        info,
        json!([
            {"ImageType":"Primary","Width":16,"Height":8,"Size":204,"ImageTag":item["ImageTags"]["Primary"]},
            {"ImageType":"Backdrop","ImageIndex":0,"Width":1,"Height":1,"Size":137,"ImageTag":item["BackdropImageTags"][0]}
        ])
    );
    artwork::select(&pool, c.admin, c.movie, Primary, &gray(20))
        .await
        .unwrap();
    let replaced = c.json(&path).await;
    assert_ne!(replaced[0]["ImageTag"], info[0]["ImageTag"]);
    assert_eq!(replaced[0]["Width"], 1);
    assert_eq!(replaced[0]["Size"], 70);
    assert_eq!(replaced[1], info[1]);
    artwork::unlock(&pool, c.admin, c.movie, Primary)
        .await
        .unwrap();
    assert_eq!(c.json(&path).await, info);
    request(&c.app, None, "GET", &path, StatusCode::UNAUTHORIZED).await;
    c.read("GET", "/Items/wrong/Images", StatusCode::BAD_REQUEST)
        .await;
    accounts::set_grant(&pool, c.admin, c.reader, c.library, false)
        .await
        .unwrap();
    c.read("GET", &path, StatusCode::NOT_FOUND).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn image_parameters_check_the_index_and_reject_malformed_values_for_get_and_head(
    pool: PgPool,
) {
    let c = Catalog::new(&pool).await;
    let path = format!("/Items/{}/Images", c.movie);
    artwork::select(&pool, c.admin, c.movie, Primary, &png())
        .await
        .unwrap();
    for method in ["GET", "HEAD"] {
        for suffix in ["Primary/1", "Primary/-1", "Primary?imageIndex=1", "Thumb"] {
            c.read(method, &format!("{path}/{suffix}"), StatusCode::NOT_FOUND)
                .await;
        }
        for (suffix, field) in [
            ("Miscellaneous", "imageType"),
            ("Primary/wrong", "imageIndex"),
            ("Primary?imageIndex=wrong", "imageIndex"),
            ("Primary/0?maxWidth=wrong", "maxWidth"),
            ("Primary?quality=bad", "quality"),
        ] {
            let (_, body) = c
                .read(method, &format!("{path}/{suffix}"), StatusCode::BAD_REQUEST)
                .await;
            if method == "GET" {
                let error: Value = serde_json::from_slice(&body).unwrap();
                assert!(error["errors"][field].is_array(), "{error}");
            }
        }
        c.read(method, &format!("{path}/primary/00"), StatusCode::OK)
            .await;
    }
}
