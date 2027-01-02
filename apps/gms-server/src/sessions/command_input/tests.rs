// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 OpenAPI and synthetic HTTP/WebSocket observations for #91.
//! GMS additionally rejects ambiguous or conflicting controller identities.

use super::*;
use axum::{
    body::to_bytes,
    http::{StatusCode, header::CONTENT_TYPE},
    response::IntoResponse,
};
use serde_json::json;

const ACTOR: Uuid = Uuid::from_u128(42);
const SIMPLE: &str = "0000000000000000000000000000002a";

fn headers() -> HeaderMap {
    HeaderMap::from_iter([(CONTENT_TYPE, "application/json".parse().unwrap())])
}

async fn invalid(result: HttpResult<Command>, fields: &[&str]) {
    let response = result.map(|_| ()).into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{fields:?}");
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let problem: Value = serde_json::from_slice(&body).unwrap();
    for field in fields {
        assert!(problem["errors"][field].is_array(), "{field}: {problem}");
    }
}

#[test]
fn playstate_canonicalizes_commands_and_omits_unspecified_ticks() {
    for (input, expected) in [
        ("Pause", "Pause"),
        ("seek", "Seek"),
        ("playpause", "PlayPause"),
    ] {
        let command = playstate(ACTOR, input, None).unwrap();
        assert_eq!(command.kind, "Playstate");
        assert_eq!(
            command.data,
            json!({"Command":expected, "ControllingUserId":SIMPLE})
        );
    }
}

#[test]
fn seek_encodes_ticks_as_a_number_and_uses_the_authenticated_id() {
    let query =
        "seekPositionTicks=123400000&controllingUserId=00000000-0000-0000-0000-00000000002A";
    let command = playstate(ACTOR, "Seek", Some(query)).unwrap();
    assert_eq!(
        command.data,
        json!({
            "Command":"Seek", "SeekPositionTicks":123400000, "ControllingUserId":SIMPLE
        })
    );
}

#[tokio::test]
async fn paths_reject_commands_from_another_family_and_invalid_ticks() {
    invalid(playstate(ACTOR, "MoveUp", None), &["command"]).await;
    invalid(general(ACTOR, "Pause"), &["command"]).await;
    for query in [
        "seekPositionTicks=bad",
        "seekPositionTicks=9223372036854775808",
        "seekPositionTicks=1&SeekPositionTicks=2",
    ] {
        invalid(
            playstate(ACTOR, "Seek", Some(query)),
            &["seekPositionTicks"],
        )
        .await;
    }
}

#[test]
fn general_and_system_paths_supply_empty_arguments() {
    for (input, name) in [("Select", "Select"), ("gohome", "GoHome")] {
        let command = general(ACTOR, input).unwrap();
        assert_eq!(command.kind, "GeneralCommand");
        assert_eq!(
            command.data,
            json!({"Name":name, "Arguments":{}, "ControllingUserId":SIMPLE})
        );
    }
}

#[test]
fn full_command_preserves_string_arguments_and_defaults_to_move_up() {
    let input = r#"{"Name":"SetVolume","Arguments":{"Volume":"41"}}"#;
    let command = full(ACTOR, &headers(), Ok(input.into())).unwrap();
    assert_eq!(command.kind, "GeneralCommand");
    assert_eq!(
        command.data,
        json!({
            "Name":"SetVolume", "Arguments":{"Volume":"41"}, "ControllingUserId":SIMPLE
        })
    );
    let default = full(ACTOR, &headers(), Ok("{}".into())).unwrap();
    assert_eq!(
        default.data,
        json!({"Name":"MoveUp", "Arguments":{}, "ControllingUserId":SIMPLE})
    );
}

#[tokio::test]
async fn full_command_rejects_unknown_names_and_non_string_maps() {
    for (body, path) in [
        ("[]", "$"),
        (r#"{"Name":"Unknown"}"#, "$.Name"),
        (r#"{"Name":null}"#, "$.Name"),
        (r#"{"Arguments":[]}"#, "$.Arguments"),
        (r#"{"Arguments":{"Volume":41}}"#, "$.Arguments.Volume"),
    ] {
        invalid(full(ACTOR, &headers(), Ok(body.into())), &["command", path]).await;
    }
}

#[tokio::test]
async fn controller_claims_cannot_impersonate_another_account() {
    for query in [
        "controllingUserId=00000000000000000000000000000001",
        "controllingUserId=0000000000000000000000000000002a&ControllingUserId=00000000000000000000000000000001",
    ] {
        invalid(
            playstate(ACTOR, "Pause", Some(query)),
            &["controllingUserId"],
        )
        .await;
    }
    let body = r#"{"Name":"Select","ControllingUserId":"00000000000000000000000000000001"}"#;
    invalid(
        full(ACTOR, &headers(), Ok(body.into())),
        &["ControllingUserId"],
    )
    .await;
}

#[test]
fn messages_become_server_display_commands_with_an_optional_string_timeout() {
    for (body, arguments) in [
        (
            r#"{"Text":"Hello","Header":"From B","TimeoutMs":2000}"#,
            json!({"Header":"From B","Text":"Hello","TimeoutMs":"2000"}),
        ),
        (
            r#"{"Text":"Hello"}"#,
            json!({"Header":"Message from Server","Text":"Hello"}),
        ),
    ] {
        let command = message(&headers(), Ok(body.into())).unwrap();
        assert_eq!(command.kind, "GeneralCommand");
        assert_eq!(
            command.data,
            json!({"Name":"DisplayMessage","Arguments":arguments,
            "ControllingUserId":"00000000000000000000000000000000"})
        );
    }
}

#[tokio::test]
async fn messages_require_an_object_and_nonblank_text() {
    invalid(message(&headers(), Ok("null".into())), &["command", ""]).await;
    invalid(message(&headers(), Ok("[]".into())), &["command", "$"]).await;
    for input in ["{}", r#"{"Text":"   "}"#] {
        invalid(message(&headers(), Ok(input.into())), &["Text"]).await;
    }
}
