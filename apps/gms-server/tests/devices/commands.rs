// SPDX-License-Identifier: AGPL-3.0-or-later

//! #91. Control requests on unmodified Jellyfin 12.4.0 with two API logins.
//! The dedicated socket tests verify delivery independently.

use super::{Fixture, Request, StatusCode, call, json, login};
use axum::{
    body::{Body, to_bytes},
    http::header,
};
use sqlx::PgPool;
use tower::ServiceExt;

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn control_requires_an_authenticated_session_even_for_invalid_commands(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    for command in [
        "Playing/Pause",
        "Playing/Unknown",
        "Command",
        "Command/Unknown",
        "System/Unknown",
        "Message",
    ] {
        let path = format!("/Sessions/invalid/{command}");
        call(
            &f.app,
            Request::post(path),
            None,
            None,
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
    call(
        &f.app,
        Request::get("/socket"),
        None,
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let response = f
        .app
        .clone()
        .oneshot(
            Request::get("/socket")
                .header(
                    header::AUTHORIZATION,
                    format!(r#"MediaBrowser Token="{}""#, f.viewer),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn validate_request_fields_and_return_not_found_for_a_valid_command_to_a_missing_session(
    pool: PgPool,
) {
    let f = Fixture::new(&pool).await;
    let phone = login(&f.app, "Lee", "phone").await;
    let tv = f.read("/Sessions?deviceId=tv").await;
    let id = tv[0]["Id"].as_str().unwrap();
    for (command, dto) in [
        ("Playing/Pause", None),
        ("Playing/Seek?seekPositionTicks=600000000", None),
        ("Command/Select", None),
        ("System/GoHome", None),
        (
            "Command",
            Some(json!({"Name":"SetVolume","Arguments":{"Volume":"41"}})),
        ),
        ("Message", Some(json!({"Text":"Hello"}))),
    ] {
        for (target, status) in [
            (id, StatusCode::NO_CONTENT),
            ("unknown", StatusCode::NOT_FOUND),
        ] {
            let path = format!("/Sessions/{target}/{command}");
            call(
                &f.app,
                Request::post(path),
                Some(&phone),
                dto.clone(),
                status,
            )
            .await;
        }
    }
    for (command, body, key) in [
        ("Playing/Unknown", None, "command"),
        (
            "Playing/Seek?seekPositionTicks=bad",
            None,
            "seekPositionTicks",
        ),
        ("Command/UNKNOWN", None, "command"),
        ("System/Bad", None, "command"),
        ("Command", Some(json!({"Name":"Wrong"})), "$.Name"),
        ("Message", Some(json!({"Text":" "})), "Text"),
    ] {
        let error = call(
            &f.app,
            Request::post(format!("/Sessions/{id}/{command}")),
            Some(&phone),
            body,
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert!(error["errors"][key].is_array(), "{command} {key}");
    }
    for command in ["Command", "Message"] {
        let path = format!("/Sessions/{id}/{command}");
        call(
            &f.app,
            Request::post(&path),
            Some(&phone),
            None,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        )
        .await;
        let error = call(
            &f.app,
            Request::post(&path),
            Some(&phone),
            Some(json!(null)),
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert!(error["errors"]["command"].is_array());
    }
    call(
        &f.app,
        Request::post("/Sessions/Logout"),
        Some(&f.viewer),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    call(
        &f.app,
        Request::post(format!("/Sessions/{id}/Playing/Pause")),
        Some(&phone),
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t3_an_unrelated_account_cannot_send_a_stop_even_when_claiming_to_be_the_owner(
    pool: PgPool,
) {
    let f = Fixture::new(&pool).await;
    let owner = f.read("/Sessions?deviceId=office").await;
    let target = owner[0]["Id"].as_str().unwrap();
    let claimed = owner[0]["UserId"].as_str().unwrap();
    for (suffix, status) in [
        ("".to_owned(), StatusCode::FORBIDDEN),
        (
            format!("?controllingUserId={claimed}"),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let response = f
            .app
            .clone()
            .oneshot(
                Request::post(format!("/Sessions/{target}/Playing/Stop{suffix}"))
                    .header(
                        header::AUTHORIZATION,
                        format!(r#"MediaBrowser Token="{}""#, f.viewer),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        if status == StatusCode::FORBIDDEN {
            assert_eq!(response.headers()[header::CONTENT_TYPE], "text/plain");
            assert_eq!(
                to_bytes(response.into_body(), 128).await.unwrap().as_ref(),
                b"Error processing request."
            );
        }
    }
    assert_eq!(f.read("/Sessions?deviceId=office").await, owner);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn viewing_and_media_commands_distinguish_missing_fields_and_unknown_targets(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let session = f.read("/Sessions?deviceId=tv").await;
    let id = session[0]["Id"].as_str().unwrap();
    let viewer = Some(f.viewer.as_str());
    for (endpoint, required) in [
        (format!("/Sessions/{id}/Playing"), vec!["playCommand"]),
        (
            format!("/Sessions/{id}/Viewing"),
            vec!["itemId", "itemType", "itemName"],
        ),
        ("/Sessions/Viewing".to_owned(), vec!["itemId"]),
    ] {
        call(
            &f.app,
            Request::post(&endpoint),
            None,
            None,
            StatusCode::UNAUTHORIZED,
        )
        .await;
        let problem = call(
            &f.app,
            Request::post(&endpoint),
            viewer,
            None,
            StatusCode::BAD_REQUEST,
        )
        .await;
        for key in required {
            assert!(problem["errors"][key].is_array(), "{endpoint} {key}");
        }
    }
    let item = uuid::Uuid::from_u128(47).simple();
    for path in [
        format!("/Sessions/Viewing?sessionId=absent&itemId={item}"),
        format!("/Sessions/absent/Playing?itemIds={item}&playCommand=PlayNow"),
        format!("/Sessions/absent/Viewing?itemType=Movie&itemId={item}&itemName=Test"),
    ] {
        call(
            &f.app,
            Request::post(path),
            viewer,
            None,
            StatusCode::NOT_FOUND,
        )
        .await;
    }
    let invalid = call(
        &f.app,
        Request::post(format!("/Sessions/Viewing?itemId={item}")),
        viewer,
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(invalid.is_null());
    assert!(
        f.read("/Sessions?deviceId=tv").await[0]
            .get("NowViewingItem")
            .is_none()
    );
}
