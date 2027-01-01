// SPDX-License-Identifier: AGPL-3.0-or-later

use std::env;
use std::fs;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

fn audit(feature: &str) -> Output {
    audit_with_runtime(feature, None)
}

fn audit_with_runtime(feature: &str, inventory: Option<Value>) -> Output {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = env::temp_dir().join(format!(
        "gms-dependencies-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&dir).unwrap();
    let header = "# SPDX-License-Identifier: AGPL-3.0-or-later\n";
    let exclude = if feature == "together" {
        "[]"
    } else {
        r#"["media", "codec"]"#
    };
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            r#"{header}
[workspace]
members = ["player"]
exclude = {exclude}
resolver = "3"
"#
        ),
    )
    .unwrap();
    let app = format!(
        r#"[dependencies]
media = {{ path = "../media", features = ["{feature}"] }}"#
    );
    let media = format!(
        r#"links = "{}"
build = "build_media.rs"
[features]
std = ["native?/std"]
decode = ["dep:native"]
together = ["dep:native"]
ffmpeg = []
driver = []
[dependencies]
native = {{ package = "libavcodec-sys", path = "../codec", optional = true }}"#,
        if feature == "driver" {
            "avcodec"
        } else {
            "system_display"
        }
    );
    for (path, name, extra) in [
        ("player", "player", app.as_str()),
        ("media", "media", media.as_str()),
        ("codec", "libavcodec-sys", "[features]\nstd = []"),
    ] {
        let package = dir.join(path);
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(
            package.join("Cargo.toml"),
            format!(
                r#"{header}
[package]
name = "{name}"
version = "1.0.0"
edition = "2024"
license = "AGPL-3.0-or-later"
{extra}
"#
            ),
        )
        .unwrap();
        fs::write(
            package.join("src/lib.rs"),
            "// SPDX-License-Identifier: AGPL-3.0-or-later\n",
        )
        .unwrap();
    }
    fs::write(
        dir.join("media/build_media.rs"),
        "// SPDX-License-Identifier: AGPL-3.0-or-later\nfn main() {}\n",
    )
    .unwrap();
    let lock = Command::new(env!("CARGO"))
        .current_dir(&dir)
        .args(["generate-lockfile", "--offline"])
        .status()
        .unwrap();
    assert!(lock.success());
    let mut command = Command::new(env!("CARGO_BIN_EXE_dependencies"));
    if let Some(input) = inventory {
        fs::write(dir.join("runtime.json"), input.to_string()).unwrap();
        command.args(["--runtime", "runtime.json"]);
    }
    let result = command
        .current_dir(&dir)
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    result
}

#[test]
fn distinguishes_inactive_optional_codec_from_enabled_features() {
    let output = audit("std");
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = report["packages"].as_array().unwrap();
    let media = packages
        .iter()
        .find(|p| p["name"] == "media")
        .expect("missing media package in the dependency report");
    assert_eq!(media["features"], serde_json::json!(["std"]));
    assert_eq!(media["license"], "AGPL-3.0-or-later");
    assert_eq!(media["build_script"], "build_media.rs");
    assert_eq!(media["links"], "system_display");
    assert_eq!(
        media["inactive_optional"],
        serde_json::json!(["libavcodec-sys"])
    );
    assert!(packages.iter().all(|p| p["name"] != "libavcodec-sys"));
}

#[test]
fn rejects_forbidden_features_and_links_in_neutrally_named_packages() {
    for (feature, finding) in [("ffmpeg", "ffmpeg"), ("driver", "avcodec")] {
        let output = audit(feature);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let violation = format!("Forbidden dependency {finding} via player v1.0.0 -> media v1.0.0");
        assert!(errors.contains(&violation), "{errors}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["violations"], serde_json::json!([violation]));
    }
}

#[test]
fn rejects_renamed_transitive_codec_with_full_dependency_path() {
    for feature in ["decode", "together"] {
        let output = audit(feature);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            errors.contains("player v1.0.0 -> media v1.0.0 -> libavcodec-sys v1.0.0"),
            "{feature}: {errors}"
        );
    }
}

#[test]
fn reviewed_driver_is_a_versioned_boundary_without_codec_evidence() {
    let driver = json!({"name":"/usr/lib/libvulkan.so.1","version":"1.4.0"});
    let output = audit_with_runtime(
        "std",
        Some(json!({
            "loaded":[driver],
            "shipped":[driver],
            "boundaries":[{
                "name":"/usr/lib/libvulkan.so.1","version":"1.4.0",
                "kind":"driver","purpose":"GPU device discovery"
            }]
        })),
    );
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["runtime"],
        json!({
            "codec_evidence":false,
            "libraries":[{
                "name":"/usr/lib/libvulkan.so.1","version":"1.4.0",
                "loaded":true,"shipped":true,"status":"boundary",
                "kind":"driver","purpose":"GPU device discovery"
            }]
        })
    );
    assert_eq!(report["violations"], json!([]));
}

#[test]
fn rejects_loaded_or_shipped_codecs_despite_inactive_cargo_option() {
    let names = [
        "/opt/media/libavcodec.so.62",
        "@rpath/libx264.164.dylib",
        r"C:\media\AVFORMAT-62.DLL",
        "/usr/lib/libopus.so.0.10.1",
        "/app/lib/libfdk-aac.so.2",
        "/usr/lib/libSvtAv1Enc.so.3",
        "/usr/lib/libgav1.so.1",
        "/usr/lib/libFLAC.so.14",
        "/usr/lib/liba52.so.0",
        "/usr/lib/libdca.so.0",
        "/usr/lib/libass.so.9",
        "libopus-0.dll",
        "/app/bin/ffprobe.exe",
    ];
    let entries: Vec<_> = names
        .iter()
        .map(|name| json!({"name":name,"version":"1"}))
        .collect();
    let boundaries: Vec<_> = names
        .iter()
        .map(|name| {
            json!({
                "name":name,"version":"1","kind":"system","purpose":"Display integration"
            })
        })
        .collect();
    let output = audit_with_runtime(
        "std",
        Some(json!({
            "loaded":entries[..1],"shipped":entries[1..],"boundaries":boundaries
        })),
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let media = report["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "media")
        .unwrap();
    assert_eq!(media["inactive_optional"], json!(["libavcodec-sys"]));
    let findings = report["runtime"]["libraries"].as_array().unwrap();
    assert_eq!(findings.len(), names.len());
    for (index, name) in names.into_iter().enumerate() {
        let entry = findings.iter().find(|item| item["name"] == name).unwrap();
        assert_eq!(entry["status"], "forbidden", "{name}");
        assert_eq!(entry["loaded"], index == 0);
        assert_eq!(entry["shipped"], index != 0);
        assert!(
            report["violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str().unwrap().contains(name))
        );
    }
}

#[test]
fn native_inventory_requires_review_of_the_exact_file_and_version() {
    let output = audit_with_runtime(
        "std",
        Some(json!({
            "loaded":[{"name":"/usr/lib/driver.so","version":"2"}],
            "shipped":[{"name":"/app/driver.so","version":"1"}],
            "boundaries":[{"name":"/usr/lib/driver.so","version":"1","kind":"driver","purpose":"Display access"}]
        })),
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let entries = report["runtime"]["libraries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e["status"] == "unreviewed"));
}

#[test]
fn rejects_incomplete_or_unsubstantiated_inventory() {
    let library = json!({"name":"libc.so.6","version":"2.40"});
    let review =
        json!({"name":"libc.so.6","version":"2.40","kind":"system","purpose":"Process runtime"});
    let mut blank = review.clone();
    blank["purpose"] = json!(" ");
    for invalid in [
        json!({"shipped":[],"boundaries":[]}),
        json!({"loaded":[],"shipped":[],"boundaries":[review]}),
        json!({"loaded":[library],"shipped":[],"boundaries":[]}),
        json!({"loaded":[library],"shipped":[],"boundaries":[blank]}),
        json!({"loaded":[library],"shipped":[],"boundaries":[review,review]}),
    ] {
        let output = audit_with_runtime("std", Some(invalid));
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}
