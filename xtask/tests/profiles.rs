// SPDX-License-Identifier: AGPL-3.0-or-later

use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Output, Stdio};

const EXAMPLE: &str = "../contracts/media/example.json";

fn run(args: &[&str], input: Value) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_profiles"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn measure(observations: Value) -> Value {
    let output = run(
        &[EXAMPLE, "-"],
        json!({
            "scope": "synthetic", "module": "vector-test", "version": "1",
            "observations": observations
        }),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.stdout.is_empty(), "missing profile comparison");
    serde_json::from_slice(&output.stdout).unwrap()
}

// #57 T1. Independent two-frame control values for the comparison, not a codec.
#[test]
fn decoding_hevc_8_bit_does_not_prove_main_10() {
    let report = measure(json!([{
        "sample":"hevc8", "version":"1", "track":"v1", "stage":"decode",
        "result":{"units":[{"pts_ns":0,"data":"10eb"},{"pts_ns":40000000,"data":"eb10"}]}
    }]));
    assert_eq!(
        report["rows"]["hevc8/v1"]["decode"][0]["status"],
        "verified"
    );
    assert_eq!(
        report["rows"]["hevc10/v1"]["decode"][0]["status"],
        "untested"
    );
}

fn catalog(manifest: Value) -> Value {
    let output = run(&["-"], manifest);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn example() -> Value {
    serde_json::from_str(include_str!("../../contracts/media/example.json")).unwrap()
}

// #57 T2 and #12 T2. Opaque packet payloads in display order, never decoded samples.
#[test]
fn only_identical_ordered_packets_prove_the_requested_copy() {
    for (first, second, pts, want) in [
        ("a100", "b201", 20_000_000, "verified"),
        ("b201", "a100", 20_000_000, "mismatch"),
        ("a100", "b200", 20_000_000, "mismatch"),
        ("a100", "b201", 20_000_001, "mismatch"),
    ] {
        let report = measure(json!([{
            "sample":"avc", "version":"1", "track":"a1", "stage":"remux", "target":"mkv",
            "result":{"units":[{"pts_ns":0,"data":first},{"pts_ns":pts,"data":second}]}
        }]));
        let rows = &report["rows"];
        let copy = &rows["avc/a1"]["remux"][0];
        assert_eq!(copy["status"], want);
        assert_eq!(copy["target"], "mkv");
        assert_eq!(rows["avc/a1"]["decode"][0]["status"], "untested");
        assert_eq!(rows["avc/v1"]["remux"][0]["status"], "untested");
        assert_eq!(rows["av1/a1"]["remux"][0]["status"], "untested");
    }
}

// #57 T2. A packet sequence needs a target container covered by the matrix.
#[test]
fn an_unknown_remux_destination_cannot_receive_copy_evidence() {
    let mut manifest = example();
    let avc = manifest["samples"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|sample| sample["id"] == "avc")
        .unwrap();
    avc["tracks"][1]["references"][0]["target"] = json!("unknown");
    let output = run(&["-"], manifest);
    assert!(!output.status.success() && output.stdout.is_empty());
}

// #57 T3. Header control values are independent of the two expected frames.
#[test]
fn readable_header_does_not_hide_the_missing_last_frame() {
    let report = measure(json!([
        {"sample":"hevc8","version":"1","track":"v1","stage":"detect","result":{
            "header":{"container":"mkv","profile":"HEVC Main 8-bit 3840x2160 SDR",
            "language":"und","default":true,"forced":false,"external":false}}},
        {"sample":"hevc8","version":"1","track":"v1","stage":"decode",
            "result":{"units":[{"pts_ns":0,"data":"10eb"}]}}
    ]));
    let video = &report["rows"]["hevc8/v1"];
    assert_eq!(video["detect"][0]["status"], "verified");
    assert_eq!(video["decode"][0]["status"], "mismatch");
    assert_eq!(video["decode"][0]["first_difference"], 1);
    assert_eq!(video["decode"][0]["expected"], 2);
    assert_eq!(video["decode"][0]["actual"], 1);
}

// #57 T4. Both audio tracks and all subtitle selection flags must survive inventory.
#[test]
fn internal_and_sidecar_tracks_keep_independent_references() {
    let report = catalog(example());
    let rows = &report["rows"];
    for (key, profile, language, default, forced, external) in [
        (
            "avc/v1",
            "H.264 High 8-bit 1920x1080 SDR",
            "und",
            true,
            false,
            false,
        ),
        ("avc/a1", "AAC LC 2.0 48kHz", "en", true, false, false),
        ("avc/s1", "SRT", "de", false, true, true),
        (
            "hevc8/v1",
            "HEVC Main 8-bit 3840x2160 SDR",
            "und",
            true,
            false,
            false,
        ),
        ("hevc8/a1", "AC-3 5.1 48kHz", "de", true, false, false),
        ("hevc8/a2", "DTS Core 5.1 48kHz", "en", false, false, false),
        ("hevc8/s1", "ASS", "de", true, false, false),
        ("hevc8/s2", "PGS", "fr", false, true, false),
    ] {
        let track = &rows[key];
        assert_eq!(track["profile"], profile, "{key}");
        assert_eq!(track["language"], language, "{key}");
        assert_eq!(track["default"], default, "{key}");
        assert_eq!(track["forced"], forced, "{key}");
        assert_eq!(track["external"], external, "{key}");
        assert_eq!(track["detect"][0]["status"], "untested", "{key}");
        assert!(!report["open"].as_array().unwrap().contains(&json!(key)));
    }
    assert_eq!(rows["avc/s1"]["encode"][0]["status"], "not_applicable");
    assert_eq!(report["scope"], "synthetic");
    assert_eq!(report["summary"]["verified"], 0);
}

// #57 T4. Exercise filename detection only. The files are not opened.
#[test]
fn sidecar_selection_must_match_the_language_flags_and_location() {
    use gms_media::subtitle::{Format, sidecar};
    for (name, expected) in [
        ("Harbor.de.forced.srt", "verified"),
        ("Harbor.en.forced.srt", "mismatch"),
        ("Harbor.de.default.forced.srt", "mismatch"),
        ("Harbor.de.srt", "mismatch"),
    ] {
        let track = sidecar("Harbor.mp4", name).unwrap();
        assert_eq!(track.format, Format::Srt);
        let report = measure(json!([{
            "sample":"avc","version":"1","track":"s1","stage":"detect","result":{
                "header":{"container":"mp4","profile":"SRT","language":track.language,
                "default":track.default,"forced":track.forced,"external":true}
            }
        }]));
        assert_eq!(
            report["rows"]["avc/s1"]["detect"][0]["status"], expected,
            "{name}"
        );
    }
    let misplaced = measure(json!([{
        "sample":"hevc8","version":"1","track":"s2","stage":"detect","result":{
            "header":{"container":"mkv","profile":"PGS","language":"fr",
            "default":false,"forced":true,"external":true}
        }
    }]));
    assert_eq!(
        misplaced["rows"]["hevc8/s2"]["detect"][0]["status"],
        "mismatch"
    );
}

// #57 T5. A single missing stream matters even when its siblings remain.
#[test]
fn omitting_one_required_track_opens_only_its_own_row() {
    let baseline = catalog(example());
    for (case, ids) in [("remux4k", ["v1", "a1", "a2"]), ("av1", ["v1", "a1", "s1"])] {
        for id in ids {
            let mut manifest = example();
            let sample = manifest["samples"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|sample| sample["id"] == case)
                .unwrap();
            sample["tracks"]
                .as_array_mut()
                .unwrap()
                .retain(|track| track["id"] != id);
            let report = catalog(manifest);
            let key = format!("{case}/{id}");
            let mut expected = baseline["open"].as_array().unwrap().clone();
            expected.push(json!(key));
            let actual = report["open"].as_array().unwrap();
            assert_eq!(actual.len(), expected.len(), "{key}");
            assert!(expected.iter().all(|row| actual.contains(row)), "{key}");
            assert_eq!(report["rows"][&key]["detect"][0]["status"], "untested");
        }
    }
}

// #57 T5. Mandatory combinations exist outside the submitted manifest.
#[test]
fn omitted_4k_hdr_and_av1_tracks_remain_open_even_with_other_codecs_present() {
    let mut manifest = example();
    let before = catalog(manifest.clone());
    manifest["samples"]
        .as_array_mut()
        .unwrap()
        .retain(|sample| sample["id"] != "remux4k" && sample["id"] != "av1");
    let after = catalog(manifest);
    for key in ["remux4k/v1", "av1/v1", "av1/a1", "av1/s1"] {
        assert!(
            !before["open"].as_array().unwrap().contains(&json!(key)),
            "{key}"
        );
        assert!(
            after["open"].as_array().unwrap().contains(&json!(key)),
            "{key}"
        );
        assert_eq!(
            after["rows"][key]["detect"][0]["status"], "untested",
            "{key}"
        );
    }
    assert_eq!(
        after["rows"]["remux4k/v1"]["profile"],
        "HEVC Main 10 10-bit 3840x2160 HDR10"
    );
    assert_eq!(after["rows"]["av1/a1"]["profile"], "Opus 2.0 48kHz");
    assert_eq!(after["rows"]["av1/s1"]["profile"], "WebVTT");
}

// #12 T1. The synthetic direct-play input is a byte comparison, not a playable file.
#[test]
fn direct_play_and_missing_main_10_decoder_are_separate_results() {
    let report = measure(json!([
        {"sample":"hevc10","version":"1","track":"v1","stage":"detect","result":{
            "header":{"container":"mkv","profile":"HEVC Main 10 10-bit 3840x2160 SDR",
            "language":"und","default":true,"forced":false,"external":false}}},
        {"sample":"hevc10","version":"1","track":"v1","stage":"original",
            "result":{"units":[{"pts_ns":0,"data":"000102ff"}]}},
        {"sample":"hevc10","version":"1","track":"v1","stage":"decode",
            "result":{"missing":"no Main 10 decoder"}}
    ]));
    let row = &report["rows"]["hevc10/v1"];
    assert_eq!(row["detect"][0]["status"], "verified");
    assert_eq!(row["original"][0]["status"], "verified");
    assert_eq!(row["decode"][0]["status"], "missing");
    assert_eq!(row["decode"][0]["issue"], 69);
    assert_eq!(report["summary"]["verified"], 2);
}

// #12 T3. A matching vector does not override an excluded dependency.
#[test]
fn excluded_codec_is_reported_even_when_the_values_match() {
    let report = measure(json!([{
        "sample":"hevc8","version":"1","track":"v1","stage":"decode",
        "result":{"units":[{"pts_ns":0,"data":"10eb"},{"pts_ns":40000000,"data":"eb10"}]},
        "native_codec":"example-codec 1"
    }]));
    let decode = &report["rows"]["hevc8/v1"]["decode"][0];
    assert_eq!(decode["status"], "excluded");
    assert_eq!(decode["values_match"], true);
    assert_eq!(decode["native_codec"], "example-codec 1");
    assert_eq!(report["summary"]["verified"], 0);
}

#[test]
fn filter_encoder_and_segments_cannot_borrow_each_others_target_or_proof() {
    let report = measure(json!([{
        "sample":"hevc8","version":"1","track":"v1","stage":"filter",
        "target":"1080p-sdr","result":{"units":[{"pts_ns":0,"data":"7e"}]}
    }]));
    let row = &report["rows"]["hevc8/v1"];
    assert_eq!(row["filter"][0]["status"], "verified");
    assert_eq!(row["filter"][1]["target"], "720p-sdr");
    assert_eq!(row["filter"][1]["status"], "untested");
    assert_eq!(row["encode"][0]["status"], "untested");
    assert_eq!(row["segment"][0]["status"], "untested");
    assert_eq!(report["summary"]["verified"], 1);
}

#[test]
fn invalid_or_ambiguous_evidence_is_never_counted() {
    let observation = json!({
        "sample":"hevc8","version":"1","track":"v1","stage":"decode",
        "result":{"units":[{"pts_ns":0,"data":"10eb"}]}
    });
    let baseline =
        json!({"module":"test","scope":"synthetic","version":"1","observations":[observation]});
    for (field, invalid) in [
        ("sample", json!("avc")),
        ("version", json!("2")),
        ("track", json!("a2")),
        ("status", json!("verified")),
        ("target", json!("720p-sdr")),
        ("result", json!({"units":[{"pts_ns":0,"data":"invalid"}]})),
    ] {
        let mut bad = baseline.clone();
        bad["observations"][0][field] = invalid;
        let output = run(&[EXAMPLE, "-"], bad);
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{field}"
        );
    }
    let mut duplicate = baseline;
    duplicate["observations"]
        .as_array_mut()
        .unwrap()
        .push(observation);
    assert!(!run(&[EXAMPLE, "-"], duplicate).status.success());
}

#[test]
fn references_require_source_rights_version_independent_values_and_correct_profile() {
    for pointer in [
        "/samples/0/source",
        "/samples/0/rights",
        "/samples/0/version",
        "/samples/0/oracle",
        "/samples/0/tracks/0/profile",
        "/samples/0/tracks/0/language",
    ] {
        let mut invalid = example();
        *invalid.pointer_mut(pointer).unwrap() = json!(" ");
        let output = run(&["-"], invalid);
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{pointer}"
        );
    }
    let mut empty = example();
    empty["samples"][0]["tracks"][0]["references"][0]["units"] = json!([]);
    assert!(!run(&["-"], empty).status.success());
    let mut wrong = example();
    wrong["samples"][0]["tracks"][0]["profile"] = json!("HEVC Main 10 10-bit 3840x2160 SDR");
    assert!(!run(&["-"], wrong).status.success());
}

#[test]
fn empty_inventory_keeps_every_codec_profile_open() {
    let output = Command::new(env!("CARGO_BIN_EXE_profiles"))
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = report["rows"].as_object().unwrap();
    assert_eq!(rows.len(), report["open"].as_array().unwrap().len());
    assert_eq!(report["summary"]["verified"], 0);
    for container in ["mkv", "mp4"] {
        for codec in ["H.264", "HEVC Main 8-bit", "HEVC Main 10", "AV1"] {
            assert!(
                rows.values().any(|r| r["container"] == container
                    && r["profile"].as_str().unwrap().starts_with(codec)),
                "{container} {codec}"
            );
        }
    }
    for profile in [
        "SDR",
        "HDR10",
        "HDR10+",
        "Dolby Vision 5",
        "Dolby Vision 7",
        "Dolby Vision 8.1",
        "AAC",
        "AC-3",
        "E-AC-3",
        "TrueHD",
        "DTS Core",
        "DTS-HD MA",
        "FLAC",
        "Opus",
        "TrueHD Atmos",
        "E-AC-3 Atmos",
        "DTS-HD MA DTS:X",
        "SRT",
        "ASS",
        "WebVTT",
        "PGS",
    ] {
        assert!(
            rows.values()
                .any(|r| r["profile"].as_str().unwrap().contains(profile)),
            "{profile}"
        );
    }
}

// #12 T2. Copy evidence never transfers from the AVC/AAC case to AV1/Opus.
#[test]
fn copying_both_mp4_tracks_leaves_av1_and_opus_untested() {
    let report = measure(json!([
        {"sample":"avc","version":"1","track":"v1","stage":"remux","target":"mkv",
            "result":{"units":[{"pts_ns":0,"data":"c300"},{"pts_ns":40000000,"data":"d401"}]}},
        {"sample":"avc","version":"1","track":"a1","stage":"remux","target":"mkv",
            "result":{"units":[{"pts_ns":0,"data":"a100"},{"pts_ns":20000000,"data":"b201"}]}}
    ]));
    for track in ["v1", "a1"] {
        assert_eq!(
            report["rows"][format!("avc/{track}")]["remux"][0]["status"],
            "verified"
        );
        assert_eq!(
            report["rows"][format!("av1/{track}")]["remux"][0]["status"],
            "untested"
        );
    }
}

#[test]
fn dropping_an_object_audio_extension_cannot_prove_original_delivery() {
    for (sample, track, full) in [
        ("hdr10plus", "a1", "01a0"),
        ("dv7", "a1", "01a1"),
        ("dv7", "a2", "01d0"),
    ] {
        for (data, status) in [(full, "verified"), ("01", "mismatch")] {
            let report = measure(json!([{
                "sample":sample, "version":"1", "track":track, "stage":"original",
                "result":{"units":[{"pts_ns":0,"data":data}]}
            }]));
            let row = &report["rows"][format!("{sample}/{track}")];
            assert_eq!(row["original"][0]["status"], status, "{sample}/{track}");
            assert_eq!(row["decode"][0]["status"], "untested");
        }
    }
}
