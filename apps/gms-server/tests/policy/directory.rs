// SPDX-License-Identifier: AGPL-3.0-or-later

//! GetUsers, GetUserById and GetPublicUsers in Jellyfin OpenAPI 12.4.0
//! (https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json).
//! Unmodified Jellyfin 12.4.0 sorted synthetic hidden accounts by name,
//! returned an empty 401 for anonymous directory reads and an empty public
//! list. GMS further limits regular users to their own profile and gives
//! them the same 404 for another account as for an unknown account.

use super::*;

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn anonymous_directory_reads_require_authentication(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let profile = format!("/Users/{}", f.a.session.user_id.simple());
    for path in ["/Users", &profile] {
        let response = f
            .app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "GET {path}");
        assert!(
            to_bytes(response.into_body(), 1024)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

async fn get(f: &Fixture, actor: &Login, path: &str) -> Value {
    let data = request(&f.app, Some(actor), "GET", path, None, StatusCode::OK).await;
    let encoded = data.to_string();
    for secret in [
        "fixture",
        "$argon2",
        r#""Password""#,
        "PasswordHash",
        "AccessToken",
        &f.a.token,
        &f.b.token,
        &f.admin.token,
    ] {
        assert!(
            !encoded.contains(secret),
            "unexpected credential in GET {path}"
        );
    }
    data
}

fn assert_names(users: &Value, expected: &[&str]) {
    let names: Vec<_> = users
        .as_array()
        .unwrap()
        .iter()
        .map(|user| user["Name"].as_str().unwrap())
        .collect();
    assert_eq!(names, expected);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn public_directory_never_lists_hidden_accounts(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    for actor in [None, Some(&f.a), Some(&f.admin)] {
        let users = request(&f.app, actor, "GET", "/Users/Public", None, StatusCode::OK).await;
        assert!(users == json!([]));
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_directory_parameters_identify_the_offending_field(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    for (path, field) in [
        ("/Users/wrong", "userId"),
        ("/Users?isDisabled=wrong", "isDisabled"),
        ("/Users?isHidden=wrong", "isHidden"),
    ] {
        let error = request(
            &f.app,
            Some(&f.admin),
            "GET",
            path,
            None,
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(
            error["errors"],
            json!({(field): ["The value 'wrong' is not valid."]}),
            "{path}"
        );
    }
}

async fn assert_not_found(f: &Fixture, actor: &Login, target: Uuid) {
    let path = format!("/Users/{}", target.simple());
    let error = request(
        &f.app,
        Some(actor),
        "GET",
        &path,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert!(error == "User not found", "GET {path}");
}

fn without_dates(mut user: Value) -> Value {
    for field in ["LastActivityDate", "LastLoginDate"] {
        assert!(user[field].is_string(), "{field}");
        user.as_object_mut().unwrap().remove(field);
    }
    user
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn regular_user_sees_only_their_own_profile_even_after_demotion(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let own = f.a.session.user_id;
    let other = f.b.session.user_id;
    let me = without_dates(f.profile(&f.a).await);
    let list = get(&f, &f.a, "/Users").await;
    assert_names(&list, &["Alex"]);
    assert!(without_dates(list[0].clone()) == me);
    let single = get(&f, &f.a, &format!("/Users/{}", own.simple())).await;
    assert!(without_dates(single) == me);
    assert_not_found(&f, &f.a, other).await;
    assert_not_found(&f, &f.a, Uuid::nil()).await;
    assert_not_found(&f, &f.admin, Uuid::nil()).await;

    f.change(
        &f.admin,
        own,
        json!({"IsAdministrator":true}),
        StatusCode::NO_CONTENT,
    )
    .await;
    let promoted = get(&f, &f.a, "/Users").await;
    assert_names(&promoted, &["Alex", "Lee", "Robin"]);
    assert_eq!(promoted[0]["Policy"]["IsAdministrator"], true);
    assert_eq!(
        get(&f, &f.a, &format!("/Users/{other}")).await["Name"],
        "Lee"
    );

    f.change(
        &f.admin,
        own,
        json!({"IsAdministrator":false}),
        StatusCode::NO_CONTENT,
    )
    .await;
    let demoted = get(&f, &f.a, "/Users?isHidden=true&isDisabled=false").await;
    assert_names(&demoted, &["Alex"]);
    assert!(without_dates(demoted[0].clone()) == me);
    assert_not_found(&f, &f.a, other).await;
}

async fn assert_grants(f: &Fixture, alex_grant: Uuid) {
    let users = get(f, &f.admin, "/Users").await;
    assert_names(&users, &["Alex", "Lee", "Robin"]);
    assert_eq!(users[2]["Policy"]["IsAdministrator"], true);
    assert_eq!(users[2]["Policy"]["EnableAllFolders"], true);
    for (listed, actor, grant) in [(&users[0], &f.a, alex_grant), (&users[1], &f.b, f.shows)] {
        let id = actor.session.user_id.simple().to_string();
        let single = get(f, &f.admin, &format!("/Users/{id}")).await;
        for user in [listed, &single] {
            assert_eq!(user["Id"], id);
            assert_eq!(user["Policy"]["IsAdministrator"], false);
            assert_eq!(user["Policy"]["IsDisabled"], false);
            assert_eq!(user["Policy"]["IsHidden"], true);
            assert_eq!(user["Policy"]["EnableAllFolders"], false);
            assert_eq!(
                user["Policy"]["EnabledFolders"],
                json!([grant.simple().to_string()])
            );
        }
        f.check_library(actor, grant).await;
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn admin_reads_the_current_grants_for_each_target(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let replacement = library(&pool, "movies").await;
    assert_grants(&f, f.movies).await;
    f.change(
        &f.admin,
        f.a.session.user_id,
        json!({"EnableAllFolders":false,"EnabledFolders":[replacement.simple().to_string()]}),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_grants(&f, replacement).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn admin_filters_include_pending_and_disabled_accounts(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let pending = accounts::create_pending_user(&pool, f.admin.session.user_id, "Dana")
        .await
        .unwrap();
    let disabled = f.b.session.user_id;
    f.change(
        &f.admin,
        disabled,
        json!({"IsDisabled":true}),
        StatusCode::NO_CONTENT,
    )
    .await;

    let users = get(&f, &f.admin, "/Users").await;
    assert_names(&users, &["Alex", "Dana", "Lee", "Robin"]);
    for user in users.as_array().unwrap() {
        assert_eq!(user["Policy"]["IsHidden"], true);
    }
    let dana = get(&f, &f.admin, &format!("/Users/{pending}")).await;
    assert!(users[1] == dana);
    assert_eq!(dana["Id"], pending.simple().to_string());
    assert_eq!(dana["HasPassword"], false);
    assert_eq!(dana["HasConfiguredPassword"], false);
    assert_eq!(dana["Policy"]["IsDisabled"], false);
    assert_eq!(dana["Policy"]["EnabledFolders"], json!([]));
    assert!(dana.get("LastLoginDate").is_none());
    assert!(dana.get("LastActivityDate").is_none());
    let lee = get(&f, &f.admin, &format!("/Users/{disabled}")).await;
    assert!(users[2] == lee);
    assert_eq!(lee["Id"], disabled.simple().to_string());
    assert_eq!(lee["Policy"]["IsDisabled"], true);
    assert_eq!(lee["HasPassword"], true);

    for (path, names) in [
        ("/Users?isDisabled=true", &["Lee"][..]),
        ("/Users?isDisabled=false", &["Alex", "Dana", "Robin"]),
        ("/Users?isHidden=true", &["Alex", "Dana", "Lee", "Robin"]),
        ("/Users?isHidden=false", &[]),
        ("/Users?isHidden=false&isDisabled=true", &[]),
    ] {
        assert_names(&get(&f, &f.admin, path).await, names);
    }
    assert_names(&get(&f, &f.a, "/Users?isDisabled=true").await, &[]);
    assert_not_found(&f, &f.a, disabled).await;
    for path in ["/Users", &format!("/Users/{disabled}")] {
        request(
            &f.app,
            Some(&f.b),
            "GET",
            path,
            None,
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
}
