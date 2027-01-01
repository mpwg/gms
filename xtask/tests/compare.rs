// SPDX-License-Identifier: AGPL-3.0-or-later

use serde_json::{Value, json};
use std::fs;
use std::process::{self, Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

fn run(reference: &str, observed: &str) -> Output {
    static INDEX: AtomicUsize = AtomicUsize::new(0);
    let id = INDEX.fetch_add(1, Ordering::Relaxed);
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("compare-{}-{id}", process::id()));
    fs::create_dir(&dir).unwrap();
    let paths = [dir.join("reference.json"), dir.join("observed.json")];
    fs::write(&paths[0], reference).unwrap();
    fs::write(&paths[1], observed).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_compare"))
        .args(paths)
        .output()
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();
    output
}

fn trace(steps: Value) -> Value {
    json!({"source":"synthetic","version":"1.0.0","steps":steps})
}

// #33 T1. Hand-authored projection of the two calls in the synthetic v1 case.
fn titles(movie: &str, series: &str, detail: &str) -> Value {
    trace(json!([
        {"name":"list","transport":"http","method":"GET","path":"/Items","status":200,
         "headers":{}, "body":{"Items":[{"Id":movie},{"Id":series}]},"state":{},
         "ids":{"/body/Items/0/Id":"item","/body/Items/1/Id":"item"}},
        {"name":"detail","transport":"http","method":"GET","path":"/Items/{itemId}","status":200,
         "headers":{}, "body":{"Id":detail},"state":{},"ids":{"/body/Id":"item"}}
    ]))
}

#[test]
fn accepts_new_ids_but_rejects_the_series_id_in_movie_detail() {
    let reference = titles("ref-film", "ref-series", "ref-film").to_string();
    let good = run(&reference, &titles("x", "y", "x").to_string());
    assert!(good.status.success(), "consistent IDs must pass");
    let swapped = run(&reference, &titles("x", "y", "y").to_string());
    assert_eq!(swapped.status.code(), Some(1), "wrong title in step 2");
}

// #2 T1. Normalizing generated IDs must not hide a changed status.
#[test]
fn changed_status_names_the_operation_and_both_codes() {
    let reference = titles("ref-film", "ref-series", "ref-film");
    let mut observed = titles("x", "y", "x");
    observed["steps"][1]["status"] = json!(403);
    let output = run(&reference.to_string(), &observed.to_string());
    assert_eq!(output.status.code(), Some(1), "changed status in step 2");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let row = &report["steps"][1];
    assert_eq!(row["method"], "GET");
    assert_eq!(row["path"], "/Items/{itemId}");
    assert_eq!(row["expectedStatus"], 200);
    assert_eq!(row["observedStatus"], 403);
    assert_eq!(row["differences"], json!(["status"]));
}

fn examples() -> (Value, Value) {
    (
        serde_json::from_str(include_str!("../../contracts/scenarios/reference.json")).unwrap(),
        serde_json::from_str(include_str!("../../contracts/scenarios/observed.json")).unwrap(),
    )
}

fn compare(reference: &Value, observed: &Value, expected: i32) -> Value {
    let output = run(&reference.to_string(), &observed.to_string());
    assert_eq!(output.status.code(), Some(expected), "{output:?}");
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn rejects_aliasing_two_items_to_one_id() {
    let report = compare(&titles("a", "b", "a"), &titles("x", "x", "x"), 1);
    assert_eq!(
        report["steps"][0]["differences"],
        json!(["/body/Items/1/Id"])
    );
}

// #33 T2. Same successful write, different subsequent read.
#[test]
fn reports_missing_favorite_in_follow_up_read() {
    let (reference, mut observed) = examples();
    observed["steps"][4]["state"]["UserData"]["IsFavorite"] = json!(false);
    let report = compare(&reference, &observed, 1);
    assert_eq!(
        report["steps"][4]["differences"],
        json!(["/state/UserData/IsFavorite"])
    );
}

// #33 T3. The other fields in the response stay significant.
#[test]
fn masks_creation_time_but_keeps_playback_position() {
    let (reference, mut observed) = examples();
    compare(&reference, &observed, 0);
    observed["steps"][3]["body"]["UserData"]["PlaybackPositionTicks"] = json!(0);
    let report = compare(&reference, &observed, 1);
    assert_eq!(
        report["steps"][3]["differences"],
        json!(["/body/UserData/PlaybackPositionTicks"])
    );
}

#[test]
fn rejects_unmarked_changes_and_missing_or_invalid_timestamps() {
    let (mut reference, mut observed) = examples();
    for value in [json!("unknown"), json!(42), Value::Null] {
        observed["steps"][3]["body"]["DateCreated"] = value;
        compare(&reference, &observed, 1);
    }
    observed["steps"][3]["body"]
        .as_object_mut()
        .unwrap()
        .remove("DateCreated");
    compare(&reference, &observed, 1);
    reference["steps"][3]["times"] = json!([]);
    observed["steps"][3]["body"]["DateCreated"] = json!("2025-01-02T10:00:00Z");
    compare(&reference, &observed, 1);
}

#[test]
fn forbids_invalid_pointers_or_new_rules_in_the_candidate() {
    let (reference, mut observed) = examples();
    observed["steps"][1]["ids"] = json!({"/body/Name":"user"});
    assert_eq!(
        run(&reference.to_string(), &observed.to_string())
            .status
            .code(),
        Some(2)
    );
    for pointer in [
        "/body/Missing",
        "/status",
        "/body/Id",
        "/body/UserData/PlaybackPositionTicks",
    ] {
        let (mut reference, observed) = examples();
        reference["steps"][3]["times"] = json!([pointer]);
        assert_eq!(
            run(&reference.to_string(), &observed.to_string())
                .status
                .code(),
            Some(2),
            "{pointer}"
        );
    }
}

// #2 T1. A profile identifies the account established at login.
#[test]
fn login_and_profile_bind_the_same_account_and_report_status_changes() {
    let (reference, mut observed) = examples();
    let report = compare(&reference, &observed, 0);
    assert_eq!(report["steps"][1]["status"], "passed");
    observed["steps"][1]["status"] = json!(401);
    let report = compare(&reference, &observed, 1);
    let row = &report["steps"][1];
    assert_eq!(row["step"], 2);
    assert_eq!(row["path"], "/Users/Me");
    assert_eq!(row["expectedStatus"], 200);
    assert_eq!(row["observedStatus"], 401);
    assert_eq!(row["status"], "failed");
    observed["steps"][1]["status"] = json!(200);
    observed["steps"][1]["body"]["Id"] = json!("user-2");
    compare(&reference, &observed, 1);
}

#[test]
fn detects_a_leak_to_the_account_without_series_access() {
    let (reference, mut observed) = examples();
    observed["steps"][6]["body"]["Items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"Id":"show-1","Name":"Blue"}));
    observed["steps"][7]["status"] = json!(200);
    let report = compare(&reference, &observed, 1);
    assert_eq!(report["steps"][6]["differences"], json!(["/body/Items/1"]));
    assert_eq!(report["steps"][7]["differences"], json!(["status"]));
}

// #32 T3. A second verb on the same template is a second operation.
// WebSocket, dynamic stream URL and HLS are counted independently.
#[test]
fn separates_http_operations_from_supplemental_transports() {
    let (_, fixture) = examples();
    let mut post = fixture["steps"][3].clone();
    post["name"] = json!("update");
    post["method"] = json!("POST");
    let reference = trace(json!([
        fixture["steps"][3],
        post,
        fixture["steps"][8],
        fixture["steps"][9],
        fixture["steps"][10]
    ]));
    let report = compare(&reference, &reference, 0);
    assert_eq!(
        report["summary"],
        json!({"operations":2,"paths":1,"http":2,"websocket":1,"streaming":1,"hls":1})
    );
    assert_eq!(report["steps"][4]["path"], "/fixture/{itemId}/index.m3u8");
    for (index, transport) in [(0, "http"), (2, "websocket"), (3, "streaming"), (4, "hls")] {
        let mut observed = reference.clone();
        observed["steps"][index]["body"] = Value::Null;
        let report = compare(&reference, &observed, 1);
        assert_eq!(report["steps"][index]["transport"], transport);
        assert_eq!(report["steps"][index]["status"], "failed");
    }
}

#[test]
fn headers_are_case_insensitive_but_their_values_must_match() {
    let (reference, mut observed) = examples();
    observed["steps"][9]["headers"]["content-range"] = json!("bytes 0-3/9");
    let report = compare(&reference, &observed, 1);
    assert_eq!(
        report["steps"][9]["differences"],
        json!(["/headers/content-range"])
    );
    observed["steps"][9]["headers"]["Content-Range"] = json!("bytes 0-3/8");
    assert_eq!(
        run(&reference.to_string(), &observed.to_string())
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn rejects_missing_extra_reordered_or_differently_named_steps() {
    let (reference, mut observed) = examples();
    let last = observed["steps"].as_array_mut().unwrap().pop().unwrap();
    compare(&reference, &observed, 1);
    let mut extra = observed.clone();
    extra["steps"].as_array_mut().unwrap().push(last.clone());
    compare(&observed, &extra, 1);
    observed["steps"].as_array_mut().unwrap().push(last);
    observed["steps"].as_array_mut().unwrap().swap(0, 1);
    compare(&reference, &observed, 1);
    let (reference, mut observed) = examples();
    observed["steps"][0]["name"] = json!("different");
    compare(&reference, &observed, 1);
    observed["steps"][0]["name"] = json!("profile-all");
    assert_eq!(
        run(&reference.to_string(), &observed.to_string())
            .status
            .code(),
        Some(2)
    );
}

// #2 T3. This test intentionally puts synthetic markers even in field names,
// labels and paths, to catch accidental printing of arbitrary input.
#[test]
fn diagnostics_never_publish_untrusted_fields_or_values() {
    let (mut reference, mut observed) = examples();
    reference["steps"][0]["name"] = json!("MARKER-user");
    reference["steps"][0]["body"]["AccessToken"] = json!("MARKER-token");
    reference["steps"][0]["headers"]["Authorization"] = json!("MARKER-auth");
    reference["steps"][0]["body"]["MARKER-private"] = json!("MARKER-password");
    reference["steps"][0]["path"] = json!("/Users/AuthenticateByName?api_key=MARKER-token");
    observed["steps"][0]["body"]["Name"] = json!("MARKER-user");
    observed["steps"][0]["status"] = json!(401);
    let output = run(&reference.to_string(), &observed.to_string());
    assert_eq!(output.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["steps"][0]["observedStatus"], 401);
    assert!(!format!("{output:?}").contains("MARKER"));
}

#[test]
fn rejects_bad_input_without_echoing_parser_messages_or_file_names() {
    let (reference, _) = examples();
    let text = reference.to_string();
    for malformed in [
        r#"{"MARKER":true}"#,
        r#"{"source":"MARKER"}"#,
        r#"{"source":"synthetic","version":"1.0.0","steps":[]}"#,
    ] {
        let result = run(&text, malformed);
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
        assert!(!result.stderr.is_empty());
        assert!(!format!("{result:?}").contains("MARKER"));
    }
    let missing = Command::new(env!("CARGO_BIN_EXE_compare"))
        .args(["MARKER-file", "MARKER-file"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
    assert!(!format!("{missing:?}").contains("MARKER"));
}

#[test]
fn rejects_duplicate_keys_before_the_last_value_can_hide_a_mismatch() {
    let (reference, observed) = examples();
    for (original, conflicting) in [
        (
            r#""IsFavorite":true"#,
            r#""IsFavorite":false,"IsFavorite":true"#,
        ),
        (
            r#""content-length":"4""#,
            r#""content-length":"1","content-length":"4""#,
        ),
    ] {
        let candidate = observed.to_string().replace(original, conflicting);
        let result = run(&reference.to_string(), &candidate);
        assert_eq!(result.status.code(), Some(2), "{original}");
    }
}

#[test]
fn validates_each_rule_even_when_the_last_step_is_missing() {
    let (mut reference, mut observed) = examples();
    reference["steps"][10]["ids"] = json!({"/body/unknown":"item"});
    observed["steps"].as_array_mut().unwrap().pop();
    assert_eq!(
        run(&reference.to_string(), &observed.to_string())
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn applies_escaped_json_pointers_and_refuses_malformed_escapes() {
    let (mut reference, mut observed) = examples();
    reference["steps"][0]["body"]["~key/"] = json!("a");
    reference["steps"][0]["ids"]["/body/~0key~1"] = json!("user");
    observed["steps"][0]["body"]["~key/"] = json!("user-1");
    compare(&reference, &observed, 0);
    reference["steps"][0]["ids"]["/body/~key~1"] = json!("user");
    assert_eq!(
        run(&reference.to_string(), &observed.to_string())
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn accepts_utc_leap_day_but_detects_impossible_dates() {
    let (reference, mut observed) = examples();
    observed["steps"][3]["body"]["DateCreated"] = json!("2024-02-29T23:59:59+00:00");
    compare(&reference, &observed, 0);
    for invalid in [
        "2025-02-29T12:00:00Z",
        "2024-02-29T24:00:00Z",
        "2024-02-29T23:59:59.Z",
    ] {
        observed["steps"][3]["body"]["DateCreated"] = json!(invalid);
        compare(&reference, &observed, 1);
    }
}

#[test]
fn rejects_positional_arrays_in_place_of_trace_or_step_objects() {
    let (reference, mut observed) = examples();
    let positional = json!(["synthetic", "1.0.0", observed["steps"]]);
    let first = &observed["steps"][0];
    observed["steps"][0] = json!([
        first["name"],
        first["transport"],
        first["method"],
        first["path"],
        first["status"],
        first["headers"],
        first["body"],
        first["state"]
    ]);
    for invalid in [positional, observed] {
        assert_eq!(
            run(&reference.to_string(), &invalid.to_string())
                .status
                .code(),
            Some(2)
        );
    }
}
