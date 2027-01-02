// SPDX-License-Identifier: AGPL-3.0-or-later

//! #102. In Jellyfin 12.4.0, changing your password preserves the current
//! session. An administrator assigning a password to someone else ends
//! that person's sessions. See contracts/reference/accounts.md.

use super::*;

const PASSWORD: &str = "/Users/Password";
const FORGOT: &str = "/Users/ForgotPassword";
const PIN: &str = "/Users/ForgotPassword/Pin";

async fn sign_in(app: &Router, device: &str, password: &str) -> String {
    let dto = request(
        app,
        "/Users/AuthenticateByName",
        Some(&format!(
            r#"MediaBrowser DeviceId="{device}", Device="Screen""#
        )),
        JSON,
        json!({"Username":"Alex","Pw":password}),
        StatusCode::OK,
    )
    .await;
    format!(
        r#"MediaBrowser Token="{}""#,
        dto["AccessToken"].as_str().unwrap()
    )
}

async fn check_session(app: &Router, auth: &str, expected: StatusCode) {
    let response = app
        .clone()
        .oneshot(
            Request::get("/Users/Me")
                .header(header::AUTHORIZATION, auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), expected);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn self_change_and_admin_assignment_revoke_different_devices(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let user = admin
        .create(json!({"Name":"Alex","Password":"first"}), StatusCode::OK)
        .await;
    let target = user["Id"].as_str().unwrap();
    let first = sign_in(&admin.app, "first", "first").await;
    let second = sign_in(&admin.app, "second", "first").await;
    let grant = activation::issue(&pool, admin.id, Uuid::parse_str(target).unwrap())
        .await
        .unwrap();

    let result = request(
        &admin.app,
        PASSWORD,
        Some(&first),
        JSON,
        json!({"CurrentPw":"first","NewPw":"second","ResetPassword":false}),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert!(result.is_null());
    check_session(&admin.app, &first, StatusCode::OK).await;
    check_session(&admin.app, &second, StatusCode::UNAUTHORIZED).await;
    assert!(
        activation::redeem(&pool, &grant, "unwanted".into())
            .await
            .is_err()
    );
    login(&admin.app, "Alex", "first", StatusCode::UNAUTHORIZED).await;
    let another = sign_in(&admin.app, "third", "second").await;
    let path = format!("{PASSWORD}?userId={target}");
    request(
        &admin.app,
        &path,
        Some(&admin.auth),
        JSON,
        json!({"newPw":"third"}),
        StatusCode::NO_CONTENT,
    )
    .await;
    for auth in [&first, &another] {
        check_session(&admin.app, auth, StatusCode::UNAUTHORIZED).await;
    }
    check_session(&admin.app, &admin.auth, StatusCode::OK).await;
    login(&admin.app, "Alex", "second", StatusCode::UNAUTHORIZED).await;
    login(&admin.app, "Alex", "third", StatusCode::OK).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn rejected_password_changes_keep_the_session_and_hide_secrets(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    admin
        .create(json!({"Name":"Alex","Password":"first"}), StatusCode::OK)
        .await;
    let own = sign_in(&admin.app, "first", "first").await;
    let foreign = format!("{PASSWORD}?userId={}", admin.id.simple());
    let absent = format!("{PASSWORD}?userId={}", Uuid::from_u128(47));
    let bad_id = format!("{PASSWORD}?userId=wrong");
    let body = json!({"CurrentPw":"incorrect fixture","NewPw":"not echoed"});
    let err = request(
        &admin.app,
        PASSWORD,
        Some(&own),
        JSON,
        &body,
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(err, "Invalid user or password entered.");
    let err = request(
        &admin.app,
        &foreign,
        Some(&own),
        JSON,
        &body,
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(err, "User is not allowed to update the password.");
    let err = request(
        &admin.app,
        &absent,
        Some(&admin.auth),
        JSON,
        &body,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(err["status"], 404);
    request(
        &admin.app,
        &bad_id,
        None,
        JSON,
        &body,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let err = request(
        &admin.app,
        &bad_id,
        Some(&admin.auth),
        JSON,
        &body,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        err["errors"]["userId"],
        json!(["The value 'wrong' is not valid."])
    );
    for payload in [
        "null",
        "{}",
        r#"{"CurrentPw":"first","NewPw":"not echoed"} {}"#,
        r#"{"CurrentPw":"first","NewPw":""}"#,
        r#"{"CurrentPw":"first","NewPw":"a","newPw":"not echoed"}"#,
        r#"{"CurrentPw":"first","NewPw":false}"#,
        r#"{"CurrentPw":"first","ResetPassword":true}"#,
        r#"{"CurrentPassword":"unsupported","NewPw":"not echoed"}"#,
    ] {
        let reply = request(
            &admin.app,
            PASSWORD,
            Some(&own),
            JSON,
            payload,
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(reply["status"], 400);
        let text = reply.to_string();
        assert!(!text.contains("first") && !text.contains("not echoed"));
    }
    check_session(&admin.app, &own, StatusCode::OK).await;
    login(&admin.app, "Alex", "first", StatusCode::OK).await;
    login(&admin.app, "Robin", "fixture", StatusCode::OK).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn public_recovery_directs_everyone_to_an_administrator_without_mutation(pool: PgPool) {
    let admin = Admin::new(&pool).await;
    let user = admin
        .create(json!({"Name":"Alex","Password":"first"}), StatusCode::OK)
        .await;
    let user = Uuid::parse_str(user["Id"].as_str().unwrap()).unwrap();
    let auth = sign_in(&admin.app, "first", "first").await;
    let grant = activation::issue(&pool, admin.id, user).await.unwrap();
    for name in ["Alex", "Unknown", "Robin"] {
        let action = request(
            &admin.app,
            FORGOT,
            None,
            JSON,
            json!({"EnteredUsername":name}),
            StatusCode::OK,
        )
        .await;
        assert_eq!(action, json!({"Action":"ContactAdmin"}));
    }
    let invalid = request(
        &admin.app,
        PIN,
        None,
        JSON,
        json!({"Pin":grant}),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(invalid, "Error processing request.");
    check_session(&admin.app, &auth, StatusCode::OK).await;
    login(&admin.app, "Alex", "first", StatusCode::OK).await;
    activation::redeem(&pool, &grant, "assigned".into())
        .await
        .unwrap();
    login(&admin.app, "Alex", "assigned", StatusCode::OK).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn recovery_rejects_missing_and_invalid_fields(pool: PgPool) {
    let app = gms_server::router(pool).await.unwrap();
    for (url, field, model) in [
        (FORGOT, "EnteredUsername", "forgotPasswordRequest"),
        (PIN, "Pin", "forgotPasswordPinRequest"),
    ] {
        for (body, key) in [
            (Value::Null, ""),
            (json!({}), "$"),
            (json!({(field):" "}), field),
        ] {
            let error = request(&app, url, None, JSON, body, StatusCode::BAD_REQUEST).await;
            assert!(error["errors"][key].is_array());
            if key != field {
                assert!(error["errors"][model].is_array());
            }
        }
        request(
            &app,
            url,
            None,
            "text/plain",
            "{}",
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        )
        .await;
    }
}
