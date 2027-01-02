// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 OpenAPI and synthetic HTTP/WebSocket observations for #91.

use super::{display, play, viewing};
use axum::{
    body::to_bytes,
    http::StatusCode,
    response::{IntoResponse, Result as HttpResult},
};
use serde_json::{Value, json};
use uuid::Uuid;

const ACTOR: Uuid = Uuid::from_u128(42);
const ITEM: &str = "000000000000000000000000000000ab";

#[test]
fn play_now_sends_the_authenticated_controller_and_only_explicit_fields() {
    let query = "playCommand=PlayNow&itemIds=00000000-0000-0000-0000-0000000000AB";
    let command = play(Some(query)).unwrap().command(ACTOR);
    assert_eq!(command.kind, "Play");
    assert_eq!(
        command.data,
        json!({
            "PlayCommand":"PlayNow",
            "ItemIds":[ITEM],
            "ControllingUserId":"0000000000000000000000000000002a"
        })
    );
}

async fn invalid<T>(result: HttpResult<T>, fields: &[&str]) {
    let response = result.map(|_| ()).into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{fields:?}");
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let problem: Value = serde_json::from_slice(&body).unwrap();
    let errors = problem["errors"].as_object().unwrap();
    assert_eq!(errors.len(), fields.len(), "{problem}");
    for field in fields {
        assert!(
            errors.get(*field).is_some_and(Value::is_array),
            "{field}: {problem}"
        );
    }
}

#[test]
fn play_next_keeps_queue_order_and_numeric_options() {
    let query = concat!(
        "PlayCommand=playnext&itemIds=000000000000000000000000000000AB,invalid,",
        "000000000000000000000000000000CD&ItemIds=000000000000000000000000000000ab",
        "&audioStreamIndex=1&SubtitleStreamIndex=-1&startIndex=1&startPositionTicks=5000000",
        "&mediaSourceId=00000000-0000-0000-0000-0000000000EF"
    );
    let command = play(Some(query)).unwrap().command(ACTOR);
    assert_eq!(
        command.data,
        json!({
            "PlayCommand":"PlayNext",
            "ItemIds":[ITEM, "000000000000000000000000000000cd", ITEM],
            "MediaSourceId":"000000000000000000000000000000ef",
            "AudioStreamIndex":1, "SubtitleStreamIndex":-1, "StartIndex":1,
            "StartPositionTicks":5000000,
            "ControllingUserId":"0000000000000000000000000000002a"
        })
    );
}

#[test]
fn missing_or_malformed_queue_entries_do_not_prevent_play_commands() {
    for (query, expected) in [
        ("playCommand=playlast", "PlayLast"),
        ("playCommand=PLAYSHUFFLE&itemIds=bad", "PlayShuffle"),
        ("playCommand=PlayInstantMix&itemIds=,", "PlayInstantMix"),
    ] {
        let data = play(Some(query)).unwrap().command(ACTOR).data;
        assert_eq!(data["PlayCommand"], expected, "{query}");
        assert_eq!(data["ItemIds"], json!([]), "{query}");
    }
}

#[tokio::test]
async fn play_requires_a_single_known_command() {
    for query in [
        None,
        Some("playCommand=Pause"),
        Some("playCommand=PlayNow&PlayCommand=PlayLast"),
    ] {
        invalid(play(query), &["playCommand"]).await;
    }
}

#[tokio::test]
async fn play_reports_all_invalid_numbers_and_rejects_ambiguous_options() {
    let query = concat!(
        "playCommand=PlayNext&audioStreamIndex=2147483648&subtitleStreamIndex=bad",
        "&startIndex=-2147483649&startPositionTicks=9223372036854775808"
    );
    invalid(
        play(Some(query)),
        &[
            "audioStreamIndex",
            "subtitleStreamIndex",
            "startIndex",
            "startPositionTicks",
        ],
    )
    .await;
    invalid(
        play(Some(
            "playCommand=PlayNow&startIndex=1&StartIndex=1&mediaSourceId=bad",
        )),
        &["startIndex", "mediaSourceId"],
    )
    .await;
}

#[tokio::test]
async fn queue_limit_counts_repeated_ids() {
    let mut query = format!("playCommand=PlayNow&itemIds={}", [ITEM; 256].join(","));
    assert_eq!(play(Some(&query)).unwrap().ids.len(), 256);
    query.push_str(&format!("&ItemIds={ITEM}"));
    invalid(play(Some(&query)), &["itemIds"]).await;
}

#[test]
fn display_content_uses_a_server_command_and_decodes_the_item_name() {
    let query =
        "ItemType=movie&itemId=00000000-0000-0000-0000-0000000000AB&itemName=Indigo+%26+Gold";
    let command = display(Some(query)).unwrap().command();
    assert_eq!(command.kind, "GeneralCommand");
    assert_eq!(
        command.data,
        json!({
            "Name":"DisplayContent",
            "Arguments":{"ItemId":ITEM,"ItemType":"Movie","ItemName":"Indigo & Gold"},
            "ControllingUserId":"00000000000000000000000000000000"
        })
    );
}

#[tokio::test]
async fn display_requires_a_valid_item_kind_uuid_and_bounded_name() {
    let fields = ["itemId", "itemType", "itemName"];
    invalid(display(None), &fields).await;
    invalid(
        display(Some("itemType=Unknown&itemId=bad&itemName=+")),
        &fields,
    )
    .await;
    for name in [
        "x".repeat(1025),
        "Indigo&ITEMNAME=Gold".into(),
        "Indigo%00".into(),
    ] {
        let query = format!("itemType=Movie&itemId={ITEM}&itemName={name}");
        invalid(display(Some(&query)), &["itemName"]).await;
    }
}

#[test]
fn viewing_defaults_to_current_session_when_session_id_is_absent_or_empty() {
    for (session, expected) in [
        ("", None),
        ("&sessionId=", None),
        ("&SessionId=screen", Some("screen".to_owned())),
    ] {
        let query = format!("ItemId={ITEM}{session}");
        assert_eq!(
            viewing(Some(&query)).unwrap(),
            (expected, Uuid::from_u128(0xab))
        );
    }
}

#[tokio::test]
async fn viewing_rejects_missing_invalid_or_duplicate_ids() {
    invalid(viewing(None), &["itemId"]).await;
    invalid(viewing(Some("itemId=bad")), &["itemId"]).await;
    let query = format!("itemId={ITEM}&ItemId={ITEM}&sessionId=&sessionId=screen");
    invalid(viewing(Some(&query)), &["itemId", "sessionId"]).await;
}
