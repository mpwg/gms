// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 with three films, two years and two genres.

use super::{PgPool, StatusCode, Uuid, accounts, get, selection::sample};
use serde_json::json;

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn filter_choices_match_the_genre_list_and_change_with_library_access(pool: PgPool) {
    let c = sample(&pool).await;
    let views = c.read("/UserViews").await;
    let library = views["Items"][0]["Id"].as_str().unwrap();
    let legacy = format!("/Items/Filters?ParentId={library}&IncludeItemTypes=Movie");
    let empty = json!({"Genres":[],"Tags":[],"OfficialRatings":[],"Years":[]});
    assert_eq!(c.read("/Items/Filters").await, empty);
    assert_eq!(
        c.read(&legacy).await,
        json!({"Genres":["Action","Drama"],"Tags":[],"OfficialRatings":[],"Years":[2025,2026]})
    );

    let filters = c.read("/Items/Filters2?includeItemTypes=Movie").await;
    assert_eq!(filters["Genres"].as_array().unwrap().len(), 2);
    for key in ["Tags", "AudioLanguages", "SubtitleLanguages"] {
        assert_eq!(filters[key], json!([]));
    }
    let genres = c
        .read("/Genres?includeItemTypes=Movie&fields=SortName")
        .await;
    for (index, name) in ["Action", "Drama"].into_iter().enumerate() {
        let row = &genres["Items"][index];
        let id = row["Id"].as_str().unwrap();
        assert_eq!(Uuid::parse_str(id).unwrap().simple().to_string(), id);
        assert_eq!(filters["Genres"][index], json!({"Name":name,"Id":id}));
        assert_eq!(row["Type"], "Genre");
        assert_eq!(row["Name"], name);
        assert_eq!(row["SortName"], name.to_lowercase());
        assert_eq!(row["MovieCount"], 2);
        assert_eq!(row["ChildCount"], 2);
        assert_eq!(row["SeriesCount"], 0);
        let detail = c.read(&format!("/Genres/{}", name.to_lowercase())).await;
        assert_eq!(detail["Id"], id);
        assert_eq!(detail["UserData"]["Key"], format!("Genre-{name}"));
        assert_eq!(detail["MovieCount"], 2);
        assert!(detail.get("Path").is_none());
    }
    accounts::set_grant(
        &pool,
        c.admin,
        c.reader,
        Uuid::parse_str(library).unwrap(),
        false,
    )
    .await
    .unwrap();
    assert_eq!(c.read(&legacy).await, empty);
    assert_eq!(c.read("/Items/Filters2").await["Genres"], json!([]));
    assert_eq!(c.read("/Genres").await["TotalRecordCount"], 0);
    assert_eq!(c.read("/Genres/Drama").await["MovieCount"], 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn genre_search_precedes_paging_and_count_can_be_disabled(pool: PgPool) {
    let c = sample(&pool).await;
    for (query, total, offset, name) in [
        ("startIndex=1&limit=1", 2, 1, "Drama"),
        ("searchTerm=am", 1, 0, "Drama"),
        ("nameStartsWith=A", 1, 0, "Action"),
        ("enableTotalRecordCount=false&limit=1", 0, 0, "Action"),
        (
            "sortBy=SortName&sortOrder=Descending&limit=1",
            2,
            0,
            "Drama",
        ),
    ] {
        let page = c.read(&format!("/Genres?{query}")).await;
        assert_eq!(page["TotalRecordCount"], total, "{query}");
        assert_eq!(page["StartIndex"], offset);
        assert_eq!(page["Items"].as_array().unwrap().len(), 1);
        assert_eq!(page["Items"][0]["Name"], name);
        assert!(page["Items"][0].get("MovieCount").is_none());
    }
    assert_eq!(c.read("/Genres?isFavorite=true").await["Items"], json!([]));
    assert_eq!(
        c.read("/Genres?excludeItemTypes=Movie").await["Items"],
        json!([])
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn year_pages_count_titles_before_grouping_and_keep_identity_on_detail(pool: PgPool) {
    let c = sample(&pool).await;
    let path = "/Years?includeItemTypes=Movie&limit=1";
    for (offset, expected) in [(0, "2025"), (1, "2026")] {
        let page = c.read(&format!("{path}&startIndex={offset}")).await;
        assert_eq!(page["TotalRecordCount"], 3);
        assert_eq!(page["StartIndex"], offset);
        assert_eq!(page["Items"].as_array().unwrap().len(), 1);
        let row = &page["Items"][0];
        assert_eq!(row["Name"], expected);
        assert_eq!(row["Type"], "Year");
        assert_eq!(row["UserData"]["Key"], format!("Year-{expected}"));
        assert_eq!(row["UserData"]["ItemId"], row["Id"]);
        let detail = c.read(&format!("/Years/{expected}")).await;
        assert_eq!(detail["Id"], row["Id"]);
        assert_eq!(detail["SortName"], format!("000000{expected}"));
        assert_eq!(detail["MovieCount"], if offset == 0 { 2 } else { 1 });
    }
    let empty = c.read(&format!("{path}&startIndex=2")).await;
    assert_eq!(
        empty,
        json!({"Items":[],"StartIndex":2,"TotalRecordCount":3})
    );
    let last = c
        .read(&format!(
            "{path}&sortBy=SortName&sortOrder=Descending&enableUserData=false"
        ))
        .await;
    assert_eq!(last["Items"][0]["Name"], "2026");
    assert!(last["Items"][0].get("UserData").is_none());
    assert_eq!(c.read("/Years/1995").await["Name"], "1995");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn recursive_filter_choices_include_active_tracks_on_visible_movies(pool: PgPool) {
    let c = sample(&pool).await;
    sqlx::query(
        "INSERT INTO tracks(file_id,number,kind,language)
        SELECT f.id,1,'audio',CASE WHEN l.name='Private' THEN 'fra' END
        FROM media_files f JOIN libraries l ON l.id=f.library_id",
    )
    .execute(&pool)
    .await
    .unwrap();
    let choices = c
        .read("/Items/Filters2?recursive=true&includeItemTypes=Movie")
        .await;
    assert_eq!(
        choices["AudioLanguages"],
        json!([{"Name":"Undetermined (und)","Value":"und"}])
    );
    assert_eq!(choices["SubtitleLanguages"], json!([]));
    assert_eq!(c.read("/Items/Filters2").await["AudioLanguages"], json!([]));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn facet_requests_require_a_session_and_report_invalid_parameters(pool: PgPool) {
    let c = sample(&pool).await;
    for (path, field) in [
        ("/Items/Filters?parentId=wrong", "parentId"),
        ("/Items/Filters2?recursive=wrong", "recursive"),
        ("/Genres?limit=wrong", "limit"),
        ("/Genres/Drama?userId=wrong", "userId"),
        ("/Years?startIndex=wrong", "startIndex"),
        ("/Years/wrong", "year"),
    ] {
        get(
            &c.app,
            path.split('?').next().unwrap(),
            None,
            StatusCode::UNAUTHORIZED,
        )
        .await;
        c.validation_error(path, field, "The value 'wrong' is not valid.")
            .await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn genre_identity_follows_the_same_unicode_rules_as_the_item_filter(pool: PgPool) {
    let c = sample(&pool).await;
    sqlx::query("UPDATE managed_titles SET genres=ARRAY['Straße'] WHERE sort_title='A'")
        .execute(&pool)
        .await
        .unwrap();
    let catalog = c.read("/Genres").await;
    let original = &catalog["Items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["Name"] == "Straße")
        .unwrap()["Id"];
    let detail = c.read("/Genres/STRASSE").await;
    assert_eq!(detail["Id"], *original);
    assert_eq!(detail["MovieCount"], 1);
    let path = format!(
        "/Items?genreIds={}&includeItemTypes=Movie",
        original.as_str().unwrap()
    );
    assert_eq!(c.read(&path).await["TotalRecordCount"], 1);
    sqlx::query("UPDATE managed_titles SET genres=ARRAY['STRASSE'] WHERE sort_title='B'")
        .execute(&pool)
        .await
        .unwrap();
    let changed = c.read("/Genres/Stra%C3%9Fe").await;
    assert_eq!(changed["Id"], *original);
    assert_eq!(changed["MovieCount"], 2);
    assert_eq!(c.read(&path).await["TotalRecordCount"], 2);
}
