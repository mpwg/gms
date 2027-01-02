// SPDX-License-Identifier: AGPL-3.0-or-later

//! #88, #102. Jellyfin 12.4.0 uses OrderedViews and MyMediaExcludes
//! only for the personalized library menu. GroupingOptions retains both
//! libraries. See contracts/reference/catalog.md.

use super::*;
use serde_json::json;

fn names(page: &Value) -> Vec<&str> {
    page["Items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|view| view["Name"].as_str().unwrap())
        .collect()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn preferences_cannot_expose_an_ungranted_library_or_change_another_actors_menu(
    pool: PgPool,
) {
    let c = Catalog::new(&pool).await;
    let movies = c.library(&pool, "movies", "Films", true).await;
    let series = c.library(&pool, "shows", "TV", true).await;
    let private = c.library(&pool, "shows", "Hidden", false).await;
    c.library(&pool, "movies", "Archive", true).await;
    let legacy = format!("/Users/{}/Views", c.reader.simple());
    let initial = c.read("/UserViews").await;
    assert_eq!(names(&initial), ["Archive", "Films", "TV"]);
    let settings = json!({
        "OrderedViews":[private,series,series,movies],
        "MyMediaExcludes":[series,private],
        "LatestItemsExcludes":[movies],
    });
    let response = c
        .app
        .clone()
        .oneshot(
            Request::post("/Users/Configuration")
                .header(
                    header::AUTHORIZATION,
                    format!(r#"MediaBrowser Token="{}""#, c.token),
                )
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(settings.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    for path in ["/UserViews", &legacy] {
        let visible = c.read(path).await;
        assert_eq!(names(&visible), ["Films", "Archive"]);
        assert_eq!(visible["TotalRecordCount"], 2);
        let all = c
            .read(&format!("{path}?IncludeHidden=TRUE&includeHidden=false"))
            .await;
        assert_eq!(names(&all), ["TV", "Films", "Archive"]);
        assert_eq!(all["TotalRecordCount"], 3);
        assert_eq!(
            c.read(&format!("{path}?includeHidden=false&includeHidden=true"))
                .await,
            visible
        );
    }
    let grouping = c.read("/UserViews/GroupingOptions").await;
    assert_eq!(grouping.as_array().unwrap().len(), 3);
    assert_eq!(grouping[0]["Name"], "Archive");
    assert_eq!(grouping[2]["Name"], "TV");
    let other = token(&pool, "Robin").await;
    let admin = get(&c.app, "/UserViews", Some(&other), StatusCode::OK).await;
    assert_eq!(names(&admin), ["Archive", "Films", "Hidden", "TV"]);
    accounts::set_grant(&pool, c.admin, c.reader, series, false)
        .await
        .unwrap();
    assert_eq!(
        names(&c.read("/UserViews?includeHidden=true").await),
        ["Films", "Archive"]
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn include_hidden_validation_follows_authentication(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let legacy = format!("/Users/{}/Views", c.reader.simple());
    for path in ["/UserViews", &legacy] {
        let invalid = format!("{path}?includeHidden=wrong");
        get(&c.app, &invalid, None, StatusCode::UNAUTHORIZED).await;
        c.validation_error(&invalid, "includeHidden", "The value 'wrong' is not valid.")
            .await;
        c.validation_error(
            &format!("{path}?includeHidden="),
            "includeHidden",
            "The value '' is invalid.",
        )
        .await;
    }
}
