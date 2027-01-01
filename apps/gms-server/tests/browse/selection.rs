// SPDX-License-Identifier: AGPL-3.0-or-later

//! #88. GET /Items, Jellyfin 12.4.0 and synthetic manager metadata.

use super::{Catalog, Item, PgPool, StatusCode, get, header, playable, send, to_bytes};
use gms_store::managed::{self, Service};
use serde_json::{Value, json};

pub(super) async fn sample(pool: &PgPool) -> Catalog {
    let c = Catalog::new(pool).await;
    for (name, granted) in [("Films", true), ("Private", false)] {
        let library = c.library(pool, "movies", name, granted).await;
        let instance = managed::register(pool, c.admin, library, Service::Radarr)
            .await
            .unwrap();
        for (sort, title, year, genres) in [
            ("B", "Azure", 2026, vec!["Drama", "Action"]),
            ("C", "Gold", 2025, vec!["Action"]),
            ("A", "Indigo", 2025, vec!["Drama"]),
            ("AA", "Private film", 2025, vec!["Drama"]),
        ] {
            if (sort == "AA") == granted {
                continue;
            }
            let item = playable(pool, library, Item::Movie, title).await;
            sqlx::query("INSERT INTO managed_titles(library_id,instance_id,item_id,kind,path,year,sort_title,genres)
                VALUES($1,$2,$3,'movie',$4,$5,$6,$7)")
                .bind(library).bind(instance).bind(item).bind(format!("/movies/{title}"))
                .bind(year).bind(sort).bind(genres).execute(pool).await.unwrap();
        }
    }
    c
}

fn names(page: &Value) -> Vec<&str> {
    page["Items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["Name"].as_str().unwrap())
        .collect()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn sort_names_precede_pagination_even_if_display_titles_differ(pool: PgPool) {
    let c = sample(&pool).await;
    let path = "/Items?Recursive=true&IncludeItemTypes=Movie&Fields=SortName&SortBy=SortName&SortOrder=Ascending&Limit=2";
    let first = c.read(path).await;
    assert_eq!(names(&first), ["Indigo", "Azure"]);
    assert_eq!(first["TotalRecordCount"], 3);
    assert_eq!(first["Items"][0]["SortName"], "a");
    assert!(first["Items"][0].get("Genres").is_none());
    let last = c.read(&format!("{path}&StartIndex=2")).await;
    assert_eq!(names(&last), ["Gold"]);
    assert_eq!(last["StartIndex"], 2);
    assert_eq!(last["TotalRecordCount"], 3);
    let backwards = c
        .read("/Items?sortBy=SortName&sortOrder=descending&includeItemTypes=Movie")
        .await;
    assert_eq!(names(&backwards), ["Gold", "Azure", "Indigo"]);
    assert!(backwards["Items"][0].get("SortName").is_none());
    let default_sort = c
        .read("/Items?includeItemTypes=Movie&fields=SortName")
        .await;
    assert_eq!(names(&default_sort), ["Indigo", "Azure", "Gold"]);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reference_sort_keys_order_number_groups_before_the_limit(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let films = c.library(&pool, "movies", "Film", true).await;
    for title in ["The Stone", "Moon 11", "Moon 7", "An Apple"] {
        playable(&pool, films, Item::Movie, title).await;
    }
    let page = c
        .read("/Items?sortBy=SortName&includeItemTypes=Movie&fields=SortName&limit=2")
        .await;
    assert_eq!(names(&page), ["An Apple", "Moon 7"]);
    assert_eq!(page["Items"][1]["SortName"], "moon 0000000007");
    let id = page["Items"][1]["Id"].as_str().unwrap();
    let detail = c.read(&format!("/Items/{id}")).await;
    assert_eq!(detail["SortName"], page["Items"][1]["SortName"]);
    assert_eq!(detail["Genres"], json!([]));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn genres_and_years_intersect_before_counting_or_limiting(pool: PgPool) {
    let c = sample(&pool).await;
    let page = c
        .read("/Items?Years=2025&Genres=Drama&fields=Genres&IncludeItemTypes=Movie")
        .await;
    assert_eq!(names(&page), ["Indigo"]);
    assert_eq!(page["TotalRecordCount"], 1);
    assert_eq!(page["Items"][0]["Genres"], json!(["Drama"]));
    assert_eq!(page["Items"][0]["ProductionYear"], 2025);
    for parameters in [
        "genres=Drama%7CAction&years=2027,2025",
        "genres=Drama&genres=Action&years=2025&years=2027",
    ] {
        let page = c
            .read(&format!(
                "/Items?includeItemTypes=Movie&{parameters}&sortBy=SortName"
            ))
            .await;
        assert_eq!(names(&page), ["Indigo", "Gold"]);
        assert_eq!(page["TotalRecordCount"], 2);
    }
    let empty = c.read("/Items?genres=Action&years=2026&startIndex=9").await;
    assert_eq!(
        empty,
        json!({"Items":[],"TotalRecordCount":1,"StartIndex":9})
    );
    let none = c.read("/Items?genres=Drama&years=0").await;
    assert_eq!(none["TotalRecordCount"], 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn genre_ids_from_the_visible_catalog_intersect_with_genre_names_and_years(pool: PgPool) {
    let c = sample(&pool).await;
    let genres = c.read("/Genres?includeItemTypes=Movie").await;
    assert_eq!(names(&genres), ["Action", "Drama"]);
    let action = genres["Items"][0]["Id"].as_str().unwrap();
    let drama = genres["Items"][1]["Id"].as_str().unwrap();
    let path = "/Items?recursive=true&includeItemTypes=Movie&sortBy=SortName";
    let all = &["Indigo", "Azure", "Gold"][..];
    for (query, expected) in [
        (format!("genreIds={drama}"), &["Indigo", "Azure"][..]),
        (format!("GenreIds={drama},{action}"), all),
        (format!("genreIds={drama},wrong"), &["Indigo", "Azure"]),
        (format!("genreIds={drama}%7Cwrong"), all),
        (format!("genreIds={drama}&genreIds={action}"), all),
        ("genreIds=wrong".to_owned(), all),
        (
            "genreIds=70000000-0000-4000-8000-000000000001".to_owned(),
            &[],
        ),
        (format!("genreIds={drama}&genres=Action"), &["Azure"]),
        (format!("genreIds={drama}&years=2025"), &["Indigo"]),
    ] {
        let page = c.read(&format!("{path}&{query}")).await;
        assert_eq!(names(&page), expected, "{query}");
        assert_eq!(page["TotalRecordCount"], expected.len(), "{query}");
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_year_uses_reference_plain_error_after_authentication(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let bad = "/Items?years=2025,whoops";
    get(&c.app, bad, None, StatusCode::UNAUTHORIZED).await;
    let result = send(&c.app, bad, Some(&c.token)).await;
    assert_eq!(result.status(), StatusCode::BAD_REQUEST);
    assert_eq!(result.headers()[header::CONTENT_TYPE], "text/plain");
    assert_eq!(
        to_bytes(result.into_body(), 128).await.unwrap(),
        "Error processing request."
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn successful_catalog_lists_match_the_reference_json_charset(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    for path in [
        "/Items?includeItemTypes=Movie",
        "/Items/Suggestions?type=Movie",
    ] {
        let response = send(&c.app, path, Some(&c.token)).await;
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
    }
}
