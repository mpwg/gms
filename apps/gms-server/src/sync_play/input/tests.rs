// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 public OpenAPI SyncPlay request schemas and observed
//! HTTP responses from a signed-in group member with synthetic data (#93).

use super::*;
use axum::{
    body::to_bytes,
    http::{StatusCode, header::CONTENT_TYPE},
    response::IntoResponse,
};
use serde_json::{Value, json};

const FIRST: Uuid = Uuid::from_u128(42);
const SECOND: Uuid = Uuid::from_u128(43);
const SIMPLE: &str = "0000000000000000000000000000002a";

fn request(action: &str, body: Value) -> HttpResult<Action> {
    let headers = HeaderMap::from_iter([(CONTENT_TYPE, "application/json".parse().unwrap())]);
    parse(action, &headers, Ok(body.to_string().into()))
}

#[test]
fn empty_ping_object_defaults_to_zero() {
    assert_eq!(request("Ping", json!({})).unwrap(), Action::Ping(0));
}

#[test]
fn transport_controls_need_neither_headers_nor_body() {
    for (name, action) in [
        ("Pause", Action::Pause),
        ("Stop", Action::Stop),
        ("Unpause", Action::Unpause),
    ] {
        assert_eq!(
            parse(name, &HeaderMap::new(), Ok(Bytes::new())).unwrap(),
            action
        );
    }
}

#[tokio::test]
async fn body_commands_require_json_and_report_missing_request_data() {
    for name in [
        "SetNewQueue",
        "Queue",
        "MovePlaylistItem",
        "RemoveFromPlaylist",
        "SetPlaylistItem",
        "NextItem",
        "PreviousItem",
        "SetRepeatMode",
        "SetShuffleMode",
        "Seek",
        "Ping",
        "SetIgnoreWait",
        "Ready",
        "Buffering",
    ] {
        let response = parse(name, &HeaderMap::new(), Ok("{}".into()))
            .map(|_| ())
            .into_response();
        assert_eq!(
            response.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{name}"
        );
        let response = request(name, Value::Null).map(|_| ()).into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{name}");
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        for field in ["", "requestData"] {
            assert!(problem["errors"][field].is_array(), "{name}: {problem}");
        }
    }
}

#[test]
fn queues_preserve_order_duplicates_and_the_selected_start() {
    let queue = json!({
        "PlayingQueue": [SIMPLE, SECOND, FIRST],
        "PlayingItemPosition": 2, "StartPositionTicks": 56_000_000
    });
    assert_eq!(
        request("SetNewQueue", queue).unwrap(),
        Action::SetNewQueue {
            items: vec![FIRST, SECOND, FIRST],
            index: 2,
            ticks: 56_000_000
        }
    );
    assert_eq!(
        request("SetNewQueue", json!({"playingQueue":[FIRST]})).unwrap(),
        Action::SetNewQueue {
            items: vec![FIRST],
            index: 0,
            ticks: 0
        }
    );
    for (mode, next) in [("Queue", false), ("QueueNext", true)] {
        let body = json!({"itemIds":[SECOND, FIRST], "mode":mode});
        assert_eq!(
            request("Queue", body).unwrap(),
            Action::Queue {
                items: vec![SECOND, FIRST],
                next
            }
        );
    }
}

#[test]
fn playlist_operations_address_entries_independently_of_titles() {
    for (name, expected) in [
        ("SetPlaylistItem", Action::SetPlaylistItem(FIRST)),
        ("NextItem", Action::NextItem(FIRST)),
        ("PreviousItem", Action::PreviousItem(FIRST)),
    ] {
        assert_eq!(
            request(name, json!({"playlistItemId":SIMPLE})).unwrap(),
            expected
        );
    }
    assert_eq!(
        request(
            "MovePlaylistItem",
            json!({"PlaylistItemId": FIRST, "NewIndex": 3})
        )
        .unwrap(),
        Action::MovePlaylistItem {
            id: FIRST,
            index: 3
        }
    );
    assert_eq!(
        request("RemoveFromPlaylist", json!({"PlaylistItemIds":[SECOND]})).unwrap(),
        Action::RemoveFromPlaylist {
            ids: vec![SECOND],
            clear: false,
            clear_playing: false
        }
    );
    assert_eq!(
        request(
            "RemoveFromPlaylist",
            json!({"clearPlaylist":true, "clearPlayingItem":true})
        )
        .unwrap(),
        Action::RemoveFromPlaylist {
            ids: vec![],
            clear: true,
            clear_playing: true
        }
    );
}

#[test]
fn playback_modes_use_the_group_wire_names_in_both_directions() {
    for (wire, value) in [
        ("RepeatOne", Repeat::RepeatOne),
        ("RepeatAll", Repeat::RepeatAll),
        ("RepeatNone", Repeat::RepeatNone),
    ] {
        assert_eq!(
            request("SetRepeatMode", json!({"mode":wire})).unwrap(),
            Action::SetRepeatMode(value)
        );
        assert_eq!(json!(value), wire);
    }
    for (wire, value) in [("Sorted", Shuffle::Sorted), ("Shuffle", Shuffle::Shuffle)] {
        assert_eq!(
            request("SetShuffleMode", json!({"Mode":wire})).unwrap(),
            Action::SetShuffleMode(value)
        );
        assert_eq!(json!(value), wire);
    }
}

#[test]
fn playback_settings_accept_nonnegative_64_bit_values_and_booleans() {
    assert_eq!(
        request("Seek", json!({"positionTicks": 5_000_000_000_i64})).unwrap(),
        Action::Seek(5_000_000_000)
    );
    assert_eq!(
        request("Ping", json!({"Ping": 25})).unwrap(),
        Action::Ping(25)
    );
    assert_eq!(
        request("SetIgnoreWait", json!({"ignoreWait":true})).unwrap(),
        Action::SetIgnoreWait(true)
    );
    assert_eq!(
        request("SetIgnoreWait", json!({})).unwrap(),
        Action::SetIgnoreWait(false)
    );
}

#[test]
fn readiness_reports_normalize_client_time_to_utc() {
    let when = DateTime::from_timestamp(60, 0).unwrap();
    let ready = json!({"playlistItemId":FIRST, "when":"1970-01-01T01:01:00+01:00",
                       "isPlaying":true, "positionTicks": 321});
    assert_eq!(
        request("Ready", ready).unwrap(),
        Action::Ready(Report {
            id: FIRST,
            ticks: 321,
            playing: true,
            when
        })
    );
    let buffering = json!({"PlaylistItemId":SIMPLE, "When":"1970-01-01T00:01:00Z"});
    assert_eq!(
        request("Buffering", buffering).unwrap(),
        Action::Buffering(Report {
            id: FIRST,
            ticks: 0,
            playing: false,
            when
        })
    );
}

#[test]
fn queue_limit_applies_to_all_batches_before_playback() {
    let items = vec![FIRST; 256];
    assert_eq!(
        request("Queue", json!({"ItemIds":items})).unwrap(),
        Action::Queue { items, next: false }
    );
    for (name, field) in [
        ("Queue", "ItemIds"),
        ("SetNewQueue", "PlayingQueue"),
        ("RemoveFromPlaylist", "PlaylistItemIds"),
    ] {
        let response = request(name, json!({(field): vec![FIRST; 257]}))
            .map(|_| ())
            .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{name}");
    }
}

#[test]
fn malformed_or_ambiguous_commands_do_not_turn_into_defaults() {
    for (name, body) in [
        ("Ping", json!([1])),
        ("Ping", json!({"Ping":1, "ping":2})),
        ("Ping", json!({"Ping":-1})),
        ("Ping", json!({"Wrong":45})),
        ("Seek", json!({"PositionTicks":-1})),
        ("Seek", json!({"PositionTicks":9223372036854775808_u64})),
        ("SetIgnoreWait", json!({"IgnoreWait":null})),
        ("SetShuffleMode", json!({"Mode":"RepeatAll"})),
        ("SetRepeatMode", json!({"Mode":{"RepeatOne":null}})),
        ("SetNewQueue", json!({"PlayingQueue":[]})),
        (
            "SetNewQueue",
            json!({"PlayingQueue":[FIRST], "PlayingItemPosition":1}),
        ),
        (
            "SetNewQueue",
            json!({"PlayingQueue":[FIRST], "StartPositionTicks":-1}),
        ),
        ("Queue", json!({"ItemIds":[FIRST], "Mode":"Other"})),
        ("Queue", json!({"ItemIds":[]})),
        (
            "MovePlaylistItem",
            json!({"PlaylistItemId":FIRST, "NewIndex":-1}),
        ),
        (
            "MovePlaylistItem",
            json!({"PlaylistItemId":FIRST, "NewIndex":256}),
        ),
        ("RemoveFromPlaylist", json!({"ClearPlayingItem":true})),
        ("NextItem", json!({"PlaylistItemId":"wrong"})),
        ("Ready", json!({"PlaylistItemId":FIRST,"When":"yesterday"})),
        (
            "Buffering",
            json!({"PlaylistItemId":FIRST,"When":"1970-01-01T00:01:00Z", "PositionTicks":-1}),
        ),
    ] {
        let response = request(name, body.clone()).map(|_| ()).into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{name}: {body}");
    }
}
