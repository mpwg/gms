// SPDX-License-Identifier: AGPL-3.0-or-later

//! Inspect the resolved Compose model with synthetic paths, without starting services.

use serde_json::Value;
use std::process::Command;

fn model() -> Value {
    let output = Command::new("docker")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "compose",
            "--project-name",
            "gms-config-test",
            "-f",
            "../deploy/compose.yaml",
            "config",
            "--format",
            "json",
        ])
        .env("GMS_MEDIA", "/fixture/media")
        .env("GMS_SECRETS", "/fixture/credentials")
        .env("GMS_PORT", "38096")
        .env("GMS_TAG", "fixture")
        .output()
        .expect("Docker Compose must be installed");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
#[ignore = "requires Docker Compose"]
fn readiness_waits_for_the_database_but_not_for_the_worker() {
    let stack = model();
    let services = &stack["services"];
    let server = &services["server"];
    assert_eq!(
        server["depends_on"]["database"]["condition"],
        "service_healthy"
    );
    assert!(server["depends_on"]["transcoder"].is_null());
    for name in ["database", "server", "transcoder"] {
        let service = &services[name];
        assert!(
            service["healthcheck"]["test"].is_array(),
            "{name} readiness"
        );
        for limit in ["cpus", "mem_limit", "pids_limit"] {
            assert!(!service[limit].is_null(), "{name} {limit}");
        }
    }
    assert!(stack["networks"]["backend"]["internal"].as_bool().unwrap());
    assert_eq!(
        services["database"]["networks"].as_object().unwrap().len(),
        1
    );
    assert!(services["database"]["networks"].get("backend").is_some());
    assert!(server["networks"].get("backend").is_some());
    assert!(
        services["database"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["target"] == "/var/lib/postgresql"
                && v["type"] == "volume"
                && v["source"] == "database")
    );
    assert_eq!(server["ports"][0]["host_ip"], "127.0.0.1");
    assert_eq!(server["ports"][0]["published"], "38096");
    assert_eq!(server["ports"].as_array().unwrap().len(), 1);
    for name in ["database", "transcoder"] {
        assert!(services[name]["ports"].is_null());
    }
}

#[test]
#[ignore = "requires Docker Compose"]
fn original_media_is_shared_read_only_and_credentials_do_not_cross_the_socket() {
    let stack = model();
    let services = &stack["services"];
    let server = &services["server"];
    assert!(server["environment"]["DATABASE_URL"].is_null());
    assert_eq!(
        server["environment"]["DATABASE_URL_FILE"],
        "/run/secrets/database_url"
    );
    assert!(server["devices"].is_null());
    let worker = &services["transcoder"];
    assert_eq!(worker["network_mode"], "none");
    assert!(worker["secrets"].is_null());
    assert_eq!(worker["environment"].as_object().unwrap().len(), 2);
    assert_eq!(worker["volumes"].as_array().unwrap().len(), 2);
    for name in ["server", "transcoder"] {
        let service = &services[name];
        assert!(service["image"].as_str().unwrap().ends_with(":fixture"));
        assert_eq!(service["read_only"], true);
        assert_eq!(service["environment"]["GMS_MEDIA_ROOT"], "/media");
        assert_eq!(
            service["environment"]["GMS_WORKER_SOCKET"],
            "/run/gms/worker.sock"
        );
        let volumes = service["volumes"].as_array().unwrap();
        assert!(volumes.iter().any(|v| v["source"] == "/fixture/media"
            && v["target"] == "/media"
            && v["read_only"] == true));
        assert!(volumes.iter().any(|v| v["source"] == "socket"
            && v["target"] == "/run/gms"
            && (v["read_only"] == true) == (name == "server")));
    }
}
