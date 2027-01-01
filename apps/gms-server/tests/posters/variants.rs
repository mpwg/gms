// SPDX-License-Identifier: AGPL-3.0-or-later

//! #90 T2. Measurements of the synthetic 16 by 8 PNG on Jellyfin 12.4.0.

use super::{Catalog, PgPool, Primary, StatusCode, artwork, header, images, posters};

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn requested_size_controls_the_pixels_and_both_verbs_describe_the_same_variant(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let path = format!("/Items/{}/Images/Primary", c.movie);
    let source = images::panel(16, 8, 90);
    artwork::select(&pool, c.admin, c.movie, Primary, &source)
        .await
        .unwrap();
    for (suffix, expected, mime) in [
        ("?maxWidth=8&maxHeight=8", (8, 4), "image/png"),
        ("/0?maxHeight=2", (4, 2), "image/png"),
        ("?maxWidth=7", (7, 4), "image/png"),
        ("?maxWidth=5", (5, 2), "image/png"),
        ("?width=8&height=8", (8, 8), "image/png"),
        ("?width=8&height=8&maxWidth=5", (5, 5), "image/png"),
        ("?width=8&maxHeight=2", (4, 2), "image/png"),
        ("?maxWidth=8&maxHeight=3", (6, 3), "image/png"),
        ("?width=32&height=2", (16, 1), "image/png"),
        ("?maxWidth=6&format=Jpg", (6, 3), "image/jpeg"),
        ("?Width=8&Quality=60&Format=jpg", (8, 4), "image/jpeg"),
        ("?format=Jpg", (16, 8), "image/jpeg"),
        ("?maxWidth=64", (16, 8), "image/png"),
        ("?maxWidth=1", (16, 8), "image/png"),
    ] {
        let target = format!("{path}{suffix}");
        let (headers, body) = c.read("GET", &target, StatusCode::OK).await;
        assert_eq!(posters::dimensions(&body).unwrap(), expected, "{target}");
        assert_eq!(headers[header::CONTENT_TYPE], mime);
        assert_eq!(headers[header::CONTENT_LENGTH], body.len().to_string());
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
        let (head, empty) = c.read("HEAD", &target, StatusCode::OK).await;
        assert!(empty.is_empty());
        assert_eq!(head, headers);
        if expected == (16, 8) && mime == "image/png" {
            assert_eq!(body, source);
        }
    }
    let (_, bytes) = c.read("GET", &path, StatusCode::OK).await;
    assert_eq!(bytes, source);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn full_image_url_obeys_the_same_grants_and_scaling_as_the_short_form(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let path = format!("/Items/{}/Images/Primary/0", c.movie);
    artwork::select(&pool, c.admin, c.movie, Primary, &images::panel(16, 8, 90))
        .await
        .unwrap();
    let long = format!("{path}/abc/Png/8/8/0/0");
    let (headers, data) = c.read("GET", &long, StatusCode::OK).await;
    assert_eq!(posters::dimensions(&data).unwrap(), (8, 4));
    let short = format!("{path}?maxWidth=8&maxHeight=8");
    assert_eq!(
        c.read("GET", &short, StatusCode::OK).await,
        (headers.clone(), data)
    );
    assert_eq!(c.read("HEAD", &long, StatusCode::OK).await.0, headers);
    super::accounts::set_grant(&pool, c.admin, c.reader, c.library, false)
        .await
        .unwrap();
    for url in [&long, &short] {
        for method in ["GET", "HEAD"] {
            c.read(method, url, StatusCode::NOT_FOUND).await;
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn format_conversion_does_not_change_the_source_and_rejects_invalid_path_arguments(
    pool: PgPool,
) {
    let c = Catalog::new(&pool).await;
    let path = format!("/Items/{}/Images/Primary/0", c.movie);
    let source = images::panel(16, 8, 90);
    artwork::select(&pool, c.admin, c.movie, Primary, &source)
        .await
        .unwrap();
    let (headers, bytes) = c
        .read(
            "GET",
            &format!("{path}?format=Webp&maxWidth=10&maxHeight=7"),
            StatusCode::OK,
        )
        .await;
    assert_eq!(headers[header::CONTENT_TYPE], "image/webp");
    let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::WebP).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (10, 5));
    assert!(decoded.into_luma8().pixels().all(|p| p[0] == 90));
    for (suffix, field) in [
        ("/abc/Original/8/8/0/0", "format"),
        ("/abc/Png/unknown/8/0/0", "maxWidth"),
        ("?percentPlayed=wrong", "percentPlayed"),
    ] {
        let (_, body) = c
            .read("GET", &format!("{path}{suffix}"), StatusCode::BAD_REQUEST)
            .await;
        let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(error["errors"][field].is_array(), "{error}");
    }
    assert_eq!(c.read("GET", &path, StatusCode::OK).await.1, source);
}
