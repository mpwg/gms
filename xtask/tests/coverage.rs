// SPDX-License-Identifier: AGPL-3.0-or-later

use serde_json::{Value, json};
use std::fs;
use std::process::{self, Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

fn run(inventory: &str, comparison: &str) -> Output {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("coverage-{}-{id}", process::id()));
    fs::create_dir(&dir).unwrap();
    let paths = [dir.join("inventory.json"), dir.join("comparison.json")];
    fs::write(&paths[0], inventory).unwrap();
    fs::write(&paths[1], comparison).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_coverage"))
        .args(paths)
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    output
}

// #2 T2. A two-operation subset of contracts/jellyfin.tsv (OpenAPI 12.4.0).
// Source labels in this fixture simulate report metadata for the CLI only.
const PATH: &str = "/Items/{itemId}/PlaybackInfo";

fn inventory() -> Value {
    json!({
        "version":"12.4.0",
        "summary":{"operations":2,"paths":1,"deprecated":0},
        "operations":[
            {"version":"12.4.0","method":"GET","path":PATH,"operationId":"GetPlaybackInfo",
             "deprecated":false,"issue":42,"status":"untested"},
            {"version":"12.4.0","method":"POST","path":PATH,"operationId":"GetPostedPlaybackInfo",
             "deprecated":false,"issue":42,"status":"untested"}
        ],
        "previousVersion":null,"changes":[]
    })
}

fn comparison() -> Value {
    json!({
        "reference":{"source":"jellyfin","version":"12.4.0"},
        "observed":{"source":"gms","version":"0.1.0"},
        "summary":{"operations":1,"paths":1,"http":1,"websocket":0,"streaming":0,"hls":0},
        "steps":[
            {"step":1,"transport":"http","method":"GET","path":PATH,
             "expectedStatus":200,"observedStatus":200,"status":"passed","differences":[]}
        ]
    })
}

fn report(inventory: &Value, comparison: &Value, code: i32) -> Value {
    let output = run(&inventory.to_string(), &comparison.to_string());
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stderr.is_empty());
    assert!(!output.stdout.is_empty(), "missing operation report");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn checking_get_leaves_post_on_the_same_path_untested() {
    let result = report(&inventory(), &comparison(), 0);
    let rows = result["operations"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["method"], "GET");
    assert_eq!(rows[0]["path"], PATH);
    assert_eq!(rows[0]["status"], "partial");
    assert_eq!(rows[1]["method"], "POST");
    assert_eq!(rows[1]["path"], PATH);
    assert_eq!(rows[1]["operationId"], "GetPostedPlaybackInfo");
    assert_eq!(rows[1]["version"], "12.4.0");
    assert_eq!(rows[1]["issue"], 42);
    assert_eq!(rows[1]["deprecated"], false);
    assert_eq!(rows[1]["status"], "untested");
    assert_eq!(result["summary"]["partial"], 1);
    assert_eq!(result["summary"]["untested"], 1);
}

#[test]
fn any_difference_wins_over_matches_for_the_same_operation() {
    let mut trace = comparison();
    trace["steps"].as_array_mut().unwrap().push(json!({
        "step":2,"transport":"http","method":"GET","path":PATH,
        "expectedStatus":401,"observedStatus":200,"status":"failed","differences":["status"]
    }));
    trace["summary"]["http"] = json!(2);
    let result = report(&inventory(), &trace, 1);
    let row = &result["operations"][0];
    assert_eq!(row["status"], "failed");
    assert_eq!(row["failedSteps"], 1);
    assert_eq!(row["matchedSteps"], 1);
    assert_eq!(result["summary"]["failed"], 1);
    assert_eq!(result["summary"]["partial"], 0);
    assert_eq!(result["summary"]["untested"], 1);
}

#[test]
fn missing_observation_is_a_difference_and_absent_report_steps_are_invalid() {
    let mut trace = comparison();
    trace["steps"][0]["observedStatus"] = Value::Null;
    trace["steps"][0]["status"] = json!("failed");
    trace["steps"][0]["differences"] = json!(["missing"]);
    assert_eq!(
        report(&inventory(), &trace, 1)["operations"][0]["status"],
        "failed"
    );
    trace["steps"] = json!([]);
    invalid(&inventory().to_string(), &trace.to_string());
    trace.as_object_mut().unwrap().remove("steps");
    invalid(&inventory().to_string(), &trace.to_string());
}

fn invalid(inventory: &str, trace: &str) {
    let output = run(inventory, trace);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("PRIVATE_MARKER"));
}

#[test]
fn rejects_mismatched_versions_and_duplicate_or_ambiguous_evidence() {
    let input = inventory().to_string();
    let trace = comparison().to_string();
    for (field, value) in [
        ("/reference/version", json!("12.3.0")),
        ("/observed/version", json!("PRIVATE_MARKER")),
        ("/observed/source", json!("PRIVATE_MARKER")),
        ("/steps/0/status", json!("unknown")),
        ("/steps/0/observedStatus", json!(404)),
        ("/steps/0/expectedStatus", Value::Null),
        ("/steps/0/differences", json!(["PRIVATE_MARKER"])),
        ("/summary/http", json!(2)),
    ] {
        let mut bad = comparison();
        *bad.pointer_mut(field).unwrap() = value;
        invalid(&input, &bad.to_string());
    }
    let mut bad = comparison();
    let duplicate = bad["steps"][0].clone();
    bad["steps"].as_array_mut().unwrap().push(duplicate);
    bad["summary"]["http"] = json!(2);
    invalid(&input, &bad.to_string());
    invalid(
        &input,
        &trace.replace("\"status\":", "\"status\":\"failed\",\"status\":"),
    );
    for (field, value) in [
        ("/version", json!("11.0.0")),
        ("/operations/0/version", json!("12.3.0")),
        ("/operations/0/path", json!("/PRIVATE_MARKER")),
        ("/operations/0/operationId", json!("PRIVATE_MARKER")),
        ("/operations/0/issue", json!(35)),
        ("/operations/0/status", json!("passed")),
        ("/summary/paths", json!(2)),
        ("/operations/1", inventory()["operations"][0].clone()),
    ] {
        let mut bad = inventory();
        *bad.pointer_mut(field).unwrap() = value;
        invalid(&bad.to_string(), &trace);
    }
}

#[test]
fn tool_only_matches_never_advance_the_contract() {
    for (source, observed) in [
        ("synthetic", "synthetic"),
        ("jellyfin", "jellyfin"),
        ("synthetic", "gms"),
        ("gms", "gms"),
    ] {
        let mut trace = comparison();
        trace["reference"]["source"] = json!(source);
        trace["observed"]["source"] = json!(observed);
        if observed == "jellyfin" {
            trace["observed"]["version"] = json!("12.4.0");
        }
        let result = report(&inventory(), &trace, 0);
        assert_eq!(result["evidence"], "tool-only");
        assert_eq!(result["summary"]["untested"], 2);
        assert_eq!(result["operations"][0]["status"], "untested");
        assert_eq!(result["operations"][0]["matchedSteps"], 1);
    }
}

#[test]
fn separate_transports_and_redacted_calls_cannot_leak_or_count_as_http_matches() {
    let mut trace = comparison();
    trace["steps"][0]["path"] = Value::Null;
    for (i, transport) in ["websocket", "streaming", "hls"].into_iter().enumerate() {
        trace["steps"].as_array_mut().unwrap().push(json!({
            "step":i+2, "transport":transport, "method":"GET","path":PATH,
            "expectedStatus":200,"observedStatus":200,"status":"passed","differences":[]
        }));
        trace["summary"][transport] = json!(1);
    }
    trace["steps"][1]["differences"] = json!(["/body/PRIVATE_MARKER"]);
    trace["steps"][1]["status"] = json!("failed");
    trace["steps"][2]["path"] = json!("/PRIVATE_MARKER");
    let mut inv = inventory();
    inv["changes"] = json!([{"path":"/PRIVATE_MARKER"}]);
    let result = report(&inv, &trace, 1);
    assert!(!result.to_string().contains("PRIVATE_MARKER"));
    assert_eq!(result["summary"]["untested"], 2);
    assert_eq!(
        result["supplementary"],
        json!({"websocket":1,"streaming":1,"hls":1,"unmappedHttp":1})
    );
}

#[test]
#[ignore = "requires target/reference/jellyfin-12.4.json"]
fn full_inventory_and_synthetic_comparison_preserve_all_gaps() {
    let inventory = Command::new(env!("CARGO_BIN_EXE_inventory"))
        .args([
            "../target/reference/jellyfin-12.4.json",
            "../contracts/jellyfin.tsv",
        ])
        .output()
        .unwrap();
    let comparison = Command::new(env!("CARGO_BIN_EXE_compare"))
        .args([
            "../contracts/scenarios/reference.json",
            "../contracts/scenarios/observed.json",
        ])
        .output()
        .unwrap();
    assert!(inventory.status.success() && comparison.status.success());
    let result = run(
        std::str::from_utf8(&inventory.stdout).unwrap(),
        std::str::from_utf8(&comparison.stdout).unwrap(),
    );
    assert!(result.status.success());
    assert!(!result.stdout.is_empty(), "missing inventory");
    let data: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(data["summary"]["untested"], 364);
    assert_eq!(data["summary"]["deprecated"], 12);
    assert_eq!(data["summary"]["paths"], 294);
    let rows = data["operations"].as_array().unwrap();
    assert_eq!(rows.len(), 364);
    assert_eq!(rows.iter().filter(|r| r["matchedSteps"] != 0).count(), 5);
}
