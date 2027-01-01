// SPDX-License-Identifier: AGPL-3.0-or-later

//! #96. Display preferences observed on the isolated Jellyfin 12.4.0 server.

use super::{
    Body, Catalog, PgPool, Request, ServiceExt, StatusCode, Uuid, Value, header, to_bytes, token,
};
use serde_json::json;

async fn write(
    c: &Catalog,
    token: Option<&str>,
    path: &str,
    data: Value,
    expected: StatusCode,
) -> Value {
    let mut request = Request::post(path).header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{token}""#),
        );
    }
    let response = c
        .app
        .clone()
        .oneshot(request.body(Body::from(data.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "{path}");
    let body = to_bytes(response.into_body(), 8192).await.unwrap();
    if expected == StatusCode::BAD_REQUEST {
        return serde_json::from_slice(&body).unwrap();
    }
    assert!(body.is_empty());
    Value::Null
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t2_sort_and_custom_settings_belong_to_one_user_client_and_view(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let other = token(&pool, "Robin").await;
    let id = Uuid::new_v4();
    let path = format!("/DisplayPreferences/{}?client=Infuse", id.simple());
    let mut data = c.read(&path).await;
    assert_eq!(data["Id"], id.to_string());
    assert_eq!(data["Client"], "Infuse");
    assert_eq!(data["SortBy"], "SortName");
    assert_eq!(data["SortOrder"], "Ascending");
    assert_eq!(data["RememberSorting"], false);
    assert_eq!(data["CustomPrefs"]["skipForwardLength"], "30000");
    assert_eq!(data["CustomPrefs"]["skipBackLength"], "10000");
    data["CustomPrefs"]["Example"] = json!("paper");
    data["SortBy"] = json!("DateCreated");
    data["SortOrder"] = json!("Descending");
    data["ScrollDirection"] = json!("Vertical");
    data["RememberSorting"] = json!(true);
    data["ShowBackdrop"] = json!(false);
    data["ShowSidebar"] = json!(true);
    write(
        &c,
        Some(&c.token),
        &path,
        data.clone(),
        StatusCode::NO_CONTENT,
    )
    .await;
    let saved = c
        .read(&format!(
            "/DisplayPreferences/{id}?Client=Infuse&UserId={}",
            c.reader
        ))
        .await;
    assert_eq!(saved, data);
    let unchanged = super::get(&c.app, &path, Some(&other), StatusCode::OK).await;
    for read in [
        unchanged,
        c.read(&path.replace("Infuse", "Plezy")).await,
        c.read(&path.replace("Infuse", "infuse")).await,
        c.read("/DisplayPreferences/usersettings?client=Infuse")
            .await,
    ] {
        assert_eq!(read["SortOrder"], "Ascending");
        assert!(read["CustomPrefs"].get("Example").is_none());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t3_another_account_cannot_read_or_change_a_view(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let owner = token(&pool, "Robin").await;
    let path = "/DisplayPreferences/usersettings?client=Infuse";
    let target = format!("{path}&userId={}", c.admin);
    let body = json!({"SortOrder":"Descending","SortBy":"DatePlayed","RememberIndexing":true});
    write(&c, Some(&owner), &target, body, StatusCode::NO_CONTENT).await;
    let before = super::get(&c.app, &target, Some(&owner), StatusCode::OK).await;
    assert_eq!(before["Id"], "3ce5b65d-e116-d731-65d1-efc4a30ec35c");
    assert_eq!(before["SortOrder"], "Descending");
    assert_eq!(before["RememberIndexing"], true);
    assert_eq!(before["CustomPrefs"]["skipForwardLength"], "15000");
    super::get(&c.app, &target, Some(&c.token), StatusCode::FORBIDDEN).await;
    write(
        &c,
        Some(&c.token),
        &target,
        json!({"SortOrder":"Ascending"}),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(
        super::get(&c.app, path, Some(&owner), StatusCode::OK).await,
        before
    );
    assert_eq!(c.read(path).await["SortOrder"], "Ascending");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn validates_client_and_order_after_login_and_keeps_the_last_value(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let missing = "/DisplayPreferences/favorites";
    let path = "/DisplayPreferences/favorites?client=Plezy";
    super::get(&c.app, path, None, StatusCode::UNAUTHORIZED).await;
    write(&c, None, path, json!({}), StatusCode::UNAUTHORIZED).await;
    c.validation_error(missing, "client", "The client field is required.")
        .await;
    c.validation_error(
        &format!("{path}&userId=invalid"),
        "userId",
        "The value 'invalid' is not valid.",
    )
    .await;
    let error = write(
        &c,
        Some(&c.token),
        missing,
        json!({}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        error["errors"]["client"],
        json!(["The client field is required."])
    );
    let before = c.read(path).await;
    assert_eq!(before["Id"], "fe3ac1ca-c1fc-c04f-b75c-ab3abf15557c");
    let error = write(
        &c,
        Some(&c.token),
        path,
        json!({"SortOrder":"wrong"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(error["errors"]["$.SortOrder"].is_array());
    assert_eq!(c.read(path).await, before);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn scalar_settings_are_normalized_and_structured_values_never_replace_them(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let path = "/DisplayPreferences/usersettings?client=Infuse";
    let values = json!({"CustomPrefs":{
        "layout":17, "negative":-2, "fraction":1.25, "Boolean":true, "no":false, "empty":null
    }});
    write(&c, Some(&c.token), path, values, StatusCode::NO_CONTENT).await;
    let saved = c.read(path).await;
    for (field, value) in [
        ("layout", "17"),
        ("negative", "-2"),
        ("fraction", "1.25"),
        ("Boolean", "true"),
        ("no", "false"),
    ] {
        assert_eq!(saved["CustomPrefs"][field], value);
    }
    assert_eq!(saved["CustomPrefs"].get("empty"), Some(&Value::Null));
    for (bad, field) in [
        (
            json!({"CustomPrefs":{"layout":{"test":"q"}}}),
            "$.CustomPrefs.layout",
        ),
        (
            json!({"CustomPrefs":{"layout":[2,1]}}),
            "$.CustomPrefs.layout",
        ),
        (json!({"CustomPrefs":[]}), "$.CustomPrefs"),
        (json!({"RememberSorting":"abc"}), "$.RememberSorting"),
    ] {
        let reply = write(&c, Some(&c.token), path, bad, StatusCode::BAD_REQUEST).await;
        assert!(reply["errors"][field].is_array(), "{reply}");
        assert!(reply["errors"]["displayPreferences"].is_array());
        assert_eq!(c.read(path).await, saved);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn empty_and_malformed_settings_use_validation_responses(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let path = "/DisplayPreferences/usersettings?client=Infuse";
    let before = c.read(path).await;
    for (body, content_type, field) in [
        ("", true, ""),
        ("null", true, ""),
        ("{", true, "$"),
        ("[]", true, "$"),
        ("", false, ""),
    ] {
        let mut request = Request::post(path).header(
            header::AUTHORIZATION,
            format!(r#"MediaBrowser Token="{}""#, c.token),
        );
        if content_type {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let response = c
            .app
            .clone()
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = if content_type {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        };
        assert_eq!(response.status(), status);
        assert!(
            response.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("application/json")
        );
        let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
        let data: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(data["status"], status.as_u16());
        if content_type {
            assert!(data["errors"][field].is_array(), "{body} -> {data}");
            assert!(data["errors"]["displayPreferences"].is_array());
        } else {
            assert_eq!(data["title"], "Unsupported Media Type");
        }
        assert_eq!(c.read(path).await, before);
    }
}
