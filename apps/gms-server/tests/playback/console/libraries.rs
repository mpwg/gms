// SPDX-License-Identifier: AGPL-3.0-or-later

//! Library administration through the same browser forms used by operators.

use super::{Library, Page, PgPool, StatusCode, get, header, sign_in, submit, web};

fn selection(page: &Page, name: &str) -> String {
    let field = page
        .html
        .split_once(&format!("name=\"{name}\""))
        .unwrap()
        .1
        .split_once("</select>")
        .unwrap()
        .0;
    field
        .split("<option ")
        .find(|option| option.contains(" selected"))
        .unwrap()
        .split_once("value=\"")
        .unwrap()
        .1
        .split_once('"')
        .unwrap()
        .0
        .to_string()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn artwork_order_changes_independently_of_text_and_fallbacks(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let library = format!("/admin/libraries/{}", movie.library);
    assert!(
        get(&app, "/admin/libraries", &cookie)
            .await
            .html
            .contains(&library)
    );
    let before = get(&app, &library, &cookie).await;
    assert_eq!(before.status, StatusCode::OK);
    let text = format!("{library}/text");
    let art = format!("{library}/artwork");
    let change = submit(
        &app,
        &cookie,
        &before,
        &text,
        "default_language=de-CH&fallbacks=de%2C+en&text_first=tvdb&text_second=tmdb",
    )
    .await;
    assert_eq!(change.status, StatusCode::SEE_OTHER);
    let step = get(&app, &library, &cookie).await;
    assert_eq!(selection(&step, "text_first"), "tvdb");
    assert_eq!(selection(&step, "art_first"), "tmdb");
    let change = submit(
        &app,
        &cookie,
        &step,
        &art,
        "art_first=fanart&art_second=tvdb&art_third=",
    )
    .await;
    assert_eq!(change.status, StatusCode::SEE_OTHER);
    assert_eq!(change.headers[header::LOCATION], library);
    let after = get(&app, &library, &cookie).await;
    for (name, value) in [
        ("text_first", "tvdb"),
        ("text_second", "tmdb"),
        ("art_first", "fanart"),
        ("art_second", "tvdb"),
        ("art_third", ""),
    ] {
        assert_eq!(selection(&after, name), value);
    }
    assert!(after.html.contains("value=\"de-ch\"") && after.html.contains("value=\"de, en\""));
    assert_eq!(
        submit(
            &app,
            &cookie,
            &after,
            &art,
            "art_first=tvdb&art_second=tvdb&art_third="
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        selection(&get(&app, &library, &cookie).await, "art_first"),
        "fanart"
    );
    let titles = get(&app, &format!("{library}/titles"), &cookie).await;
    assert_eq!(titles.status, StatusCode::OK);
    assert!(
        titles.html.contains("Amber")
            && titles
                .html
                .contains(&format!("{library}/titles/{}?language=de-ch", movie.item))
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn current_mapping_problems_are_visible_and_reading_does_not_assign_a_file(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let path = movie.dir.path().join("unassigned & unknown.mp4");
    std::fs::write(&path, super::super::original("mp4")).unwrap();
    let root = sqlx::query_scalar("SELECT id FROM media_roots WHERE library_id=$1")
        .bind(movie.library)
        .fetch_one(&pool)
        .await
        .unwrap();
    gms_store::scan::scan_root(&pool, movie.admin, root)
        .await
        .unwrap();
    let url = format!("/admin/libraries/{}/problems", movie.library);
    for _ in 0..2 {
        let page = get(&app, &url, &cookie).await;
        assert_eq!(page.status, StatusCode::OK);
        assert!(page.html.contains("unassigned &amp; unknown.mp4"));
        assert!(page.html.contains("No active movie or episode assignment."));
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM edition_files")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_directory_reports_the_field_and_keeps_the_old_readable_root(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let base = movie.dir.path().canonicalize().unwrap();
    let boundary = base
        .to_str()
        .unwrap()
        .parse::<gms_server::LibraryRoot>()
        .unwrap();
    let app = web(&movie).layer(axum::Extension(boundary));
    let cookie = sign_in(&app).await;
    let library = format!("/admin/libraries/{}", movie.library);
    let (id, original, generation): (uuid::Uuid, String, i64) =
        sqlx::query_as("SELECT id,path,scan_generation FROM media_roots WHERE library_id=$1")
            .bind(movie.library)
            .fetch_one(&pool)
            .await
            .unwrap();
    let action = format!("{library}/roots/{id}");
    let form = get(&app, &library, &cookie).await;
    assert_eq!(form.status, StatusCode::OK);
    let other = tempfile::tempdir().unwrap();
    for path in [
        base.join("missing"),
        base.join("amber.mp4"),
        other.path().canonicalize().unwrap(),
    ] {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("path", path.to_str().unwrap())
            .append_pair("generation", &generation.to_string())
            .finish();
        let reply = submit(&app, &cookie, &form, &action, &body).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        assert!(reply.html.contains("aria-invalid=\"true\""));
        assert!(
            reply
                .html
                .contains(&format!("aria-describedby=\"error-{id}\""))
        );
        assert!(reply.html.contains(&format!("id=\"error-{id}\"")));
        let current: (String, i64) =
            sqlx::query_as("SELECT path,scan_generation FROM media_roots WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(current, (original.clone(), generation));
    }
    assert_eq!(
        movie
            .read("GET", &movie.url(".mp4"), Some("bytes=1-3"), None)
            .await
            .0,
        StatusCode::PARTIAL_CONTENT
    );
    let new = base.join("new");
    std::fs::create_dir(&new).unwrap();
    let body = format!("generation={generation}&path={}", new.display());
    assert_eq!(
        submit(&app, &cookie, &form, &action, &body).await.status,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        submit(&app, &cookie, &form, &action, &body).await.status,
        StatusCode::CONFLICT
    );
    let changed = get(&app, &library, &cookie).await;
    assert!(changed.html.contains(new.to_str().unwrap()));
    assert_eq!(
        movie
            .read("GET", &movie.url(".mp4"), Some("bytes=1-3"), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}
