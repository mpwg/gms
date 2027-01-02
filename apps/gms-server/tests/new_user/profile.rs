// SPDX-License-Identifier: AGPL-3.0-or-later

//! #102. UpdateUser, UpdateUserConfiguration and DeleteUser in Jellyfin OpenAPI 12.4.0
//! (https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json).
//! With two synthetic accounts, unmodified Jellyfin 12.4.0 accepted owner and
//! administrator updates, replaced preferences and denied cross-account writes.
//! GMS also protects policy changes and disallows administrator self-deletion.

use super::*;
use axum::http::Method;

const USERS: &str = "/Users";
const CONFIG: &str = "/Users/Configuration";
const ME: &str = "/Users/Me";

async fn member(admin: &Admin) -> String {
    admin
        .create(json!({"Name":"Lee","Password":"fixture"}), StatusCode::OK)
        .await;
    let login = login(&admin.app, "Lee", "fixture", StatusCode::OK).await;
    format!(
        r#"MediaBrowser Token="{}""#,
        login["AccessToken"].as_str().unwrap()
    )
}

async fn without_body(
    app: &Router,
    method: Method,
    path: &str,
    auth: Option<&str>,
    expected: StatusCode,
) -> Value {
    let mut request = Request::builder().method(&method).uri(path);
    if let Some(auth) = auth {
        request = request.header(header::AUTHORIZATION, auth);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "{method} {path}");
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    if matches!(
        expected,
        StatusCode::NO_CONTENT | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ) {
        assert!(bytes.is_empty(), "{method} {path}");
        return Value::Null;
    }
    serde_json::from_slice(&bytes).unwrap()
}

async fn me(admin: &Admin, auth: &str) -> Value {
    without_body(&admin.app, Method::GET, ME, Some(auth), StatusCode::OK).await
}

async fn update(admin: &Admin, auth: &str, path: &str, body: Value) {
    let response = request(
        &admin.app,
        path,
        Some(auth),
        JSON,
        body,
        StatusCode::NO_CONTENT,
    )
    .await;
    assert!(response.is_null(), "POST {path}");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn administrator_renames_the_selected_account_and_updates_its_configuration(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let auth = member(&admin).await;
    let mut dto = me(&admin, &auth).await;
    let id = dto["Id"].as_str().unwrap().to_owned();
    dto["Name"] = json!("Morgan");
    dto["Configuration"]["SubtitleMode"] = json!("Always");
    let path = format!("{USERS}?userId={id}");
    update(&admin, &admin.auth, &path, dto).await;
    let updated = me(&admin, &auth).await;
    assert_eq!(updated["Id"], id);
    assert_eq!(updated["Name"], "Morgan");
    assert_eq!(updated["Configuration"]["SubtitleMode"], "Always");
    assert_eq!(me(&admin, &admin.auth).await["Name"], "Robin");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn owner_can_edit_their_profile_without_granting_themselves_privileges(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let auth = member(&admin).await;
    let original = me(&admin, &auth).await;
    let mut dto = original.clone();
    dto["Name"] = json!("Alex");
    dto["Configuration"]["AudioLanguagePreference"] = json!("deu");
    dto["Policy"]["IsAdministrator"] = json!(true);
    dto["Policy"]["EnableAllFolders"] = json!(true);
    dto["Policy"]["EnabledFolders"] = json!(["644e7eca9b044cfebdaab87b5ad1553b"]);

    update(&admin, &auth, USERS, dto).await;
    let updated = me(&admin, &auth).await;
    assert_eq!(updated["Id"], original["Id"]);
    assert_eq!(updated["Name"], "Alex");
    assert_eq!(updated["Configuration"]["AudioLanguagePreference"], "deu");
    assert_eq!(updated["Policy"], original["Policy"]);
    let session = login(&admin.app, "Alex", "fixture", StatusCode::OK).await;
    assert_eq!(session["User"]["Policy"], original["Policy"]);
    assert_eq!(session["User"]["Id"], original["Id"]);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn configuration_is_replaced_per_account_and_survives_login(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let auth = member(&admin).await;
    let before = me(&admin, &auth).await;
    let path = format!("{CONFIG}?userId={}", before["Id"].as_str().unwrap());
    let preferences = json!({
        "AudioLanguagePreference":"deu",
        "SubtitleLanguagePreference":"fra",
        "EnableNextEpisodeAutoPlay":false,
        "HidePlayedInLatest":false
    });
    update(&admin, &admin.auth, &path, preferences.clone()).await;
    let saved = me(&admin, &auth).await;
    for (field, value) in preferences.as_object().unwrap() {
        assert_eq!(&saved["Configuration"][field], value, "{field}");
    }
    let session = login(&admin.app, "Lee", "fixture", StatusCode::OK).await;
    assert_eq!(session["User"]["Configuration"], saved["Configuration"]);
    assert_eq!(
        me(&admin, &admin.auth).await["Configuration"],
        before["Configuration"]
    );

    let auth = format!(
        r#"MediaBrowser Token="{}""#,
        session["AccessToken"].as_str().unwrap()
    );
    let invalid_mode = request(
        &admin.app,
        CONFIG,
        Some(&auth),
        JSON,
        json!({"SubtitleMode":"Unknown"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(invalid_mode["errors"]["$.SubtitleMode"].is_array());
    assert!(invalid_mode["errors"]["userConfig"].is_array());
    assert_eq!(
        me(&admin, &auth).await["Configuration"],
        saved["Configuration"]
    );
    update(&admin, &auth, CONFIG, json!({"SubtitleMode":"Smart"})).await;
    let mut reset = before["Configuration"].clone();
    reset["SubtitleMode"] = json!("Smart");
    assert_eq!(me(&admin, &auth).await["Configuration"], reset);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn updates_reject_anonymous_and_cross_account_writes(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let auth = member(&admin).await;
    let before = me(&admin, &admin.auth).await;
    let mut dto = before.clone();
    dto["Name"] = json!("Alex");
    dto["Configuration"]["SubtitleMode"] = json!("None");
    for (endpoint, body, message) in [
        (
            CONFIG,
            dto["Configuration"].clone(),
            "User configuration update not allowed",
        ),
        (USERS, dto, "User update not allowed."),
    ] {
        let path = format!("{endpoint}?userId={}", admin.id.simple());
        let anonymous = request(
            &admin.app,
            &path,
            None,
            JSON,
            &body,
            StatusCode::UNAUTHORIZED,
        )
        .await;
        assert!(anonymous.is_null(), "{endpoint}");
        let denied = request(
            &admin.app,
            &path,
            Some(&auth),
            JSON,
            body,
            StatusCode::FORBIDDEN,
        )
        .await;
        assert_eq!(denied, message, "{endpoint}");
    }
    let after = me(&admin, &admin.auth).await;
    assert_eq!(after["Name"], "Robin");
    assert_eq!(after["Configuration"], before["Configuration"]);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn updates_distinguish_missing_targets_invalid_ids_and_null_bodies(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let auth = Some(admin.auth.as_str());
    let dto = me(&admin, &admin.auth).await;
    for (endpoint, body, key) in [
        (CONFIG, dto["Configuration"].clone(), "userConfig"),
        (USERS, dto, "updateUser"),
    ] {
        let missing = format!("{endpoint}?userId=1c6a9c403183413e8feca31eb54906d7");
        let mut missing_body = body.clone();
        if endpoint == USERS {
            missing_body["Id"] = json!("1c6a9c403183413e8feca31eb54906d7");
        }
        let problem = request(
            &admin.app,
            &missing,
            auth,
            JSON,
            &missing_body,
            StatusCode::NOT_FOUND,
        )
        .await;
        assert_eq!(problem["status"], 404, "{endpoint}");
        assert_eq!(problem["title"], "Not Found", "{endpoint}");
        let invalid = format!("{endpoint}?userId=invalid");
        let problem = request(
            &admin.app,
            &invalid,
            auth,
            JSON,
            body,
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert!(problem["errors"]["userId"].is_array(), "{endpoint}");
        let problem = request(
            &admin.app,
            endpoint,
            auth,
            JSON,
            Value::Null,
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert!(problem["errors"][key].is_array(), "{endpoint}");
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn missing_providers_and_duplicate_names_leave_the_profile_intact(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let auth = member(&admin).await;
    let before = me(&admin, &auth).await;
    let invalid = async |body: Value| {
        request(
            &admin.app,
            USERS,
            Some(&auth),
            JSON,
            body,
            StatusCode::BAD_REQUEST,
        )
        .await
    };
    let problem = invalid(json!({"Name":"Alex"})).await;
    assert!(problem["errors"]["Policy.AuthenticationProviderId"].is_array());
    assert!(problem["errors"]["Policy.PasswordResetProviderId"].is_array());
    let mut dto = before.clone();
    dto["Name"] = json!("Robin");
    dto["Configuration"]["SubtitleMode"] = json!("OnlyForced");
    assert_eq!(invalid(dto).await, "Error processing request.");
    let after = me(&admin, &auth).await;
    assert_eq!(after["Name"], "Lee");
    assert_eq!(after["Configuration"], before["Configuration"]);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_an_administrator_can_delete_another_user_and_revoke_their_access(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let auth = member(&admin).await;
    let user = me(&admin, &auth).await;
    let owner = Some(admin.auth.as_str());
    let target = user["Id"].as_str().unwrap();
    let own = admin.id.simple().to_string();
    let delete = async |id: &str, actor: Option<&str>, status| {
        let path = format!("{USERS}/{id}");
        without_body(&admin.app, Method::DELETE, &path, actor, status).await
    };
    delete(target, None, StatusCode::UNAUTHORIZED).await;
    delete(&own, Some(&auth), StatusCode::FORBIDDEN).await;
    delete(&own, owner, StatusCode::FORBIDDEN).await;
    let invalid = delete("invalid", owner, StatusCode::BAD_REQUEST).await;
    assert!(invalid["errors"]["userId"].is_array());
    assert_eq!(me(&admin, &auth).await["Id"], target);
    delete(target, owner, StatusCode::NO_CONTENT).await;
    without_body(
        &admin.app,
        Method::GET,
        ME,
        Some(&auth),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let missing = delete(target, owner, StatusCode::NOT_FOUND).await;
    assert_eq!(missing["status"], 404);
    assert_eq!(missing["title"], "Not Found");
    assert_eq!(me(&admin, &admin.auth).await["Id"], own);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ambiguous_targets_do_not_change_either_account(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let auth = member(&admin).await;
    let mut dto = me(&admin, &auth).await;
    let member_id = dto["Id"].as_str().unwrap().to_owned();
    dto["Name"] = json!("Unwanted");
    for path in [
        USERS.to_owned(),
        format!("{USERS}?userId={member_id}&UserId={}", admin.id),
    ] {
        let reply = request(
            &admin.app,
            &path,
            Some(&admin.auth),
            JSON,
            &dto,
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert!(reply["errors"]["userId"].is_array());
    }
    assert_eq!(me(&admin, &auth).await["Name"], "Lee");
    assert_eq!(me(&admin, &admin.auth).await["Name"], "Robin");
}
