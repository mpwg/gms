// SPDX-License-Identifier: AGPL-3.0-or-later

use std::env;
use std::fs;
use std::process::{Command, Output};

fn audit(feature: &str) -> Output {
    let dir = env::temp_dir().join(format!("gms-dependencies-{}-{feature}", std::process::id()));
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
    let result = Command::new(env!("CARGO_BIN_EXE_dependencies"))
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
