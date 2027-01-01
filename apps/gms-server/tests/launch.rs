// SPDX-License-Identifier: AGPL-3.0-or-later

use std::process::Command;

#[test]
fn malformed_key_files_fail_before_connecting_without_disclosing_the_path_or_contents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private-path");
    for data in [None, Some(b"private-marker".as_slice()), Some(&[9; 33])] {
        if let Some(data) = data {
            std::fs::write(&path, data).unwrap();
        }
        let output = Command::new(env!("CARGO_BIN_EXE_gms-server"))
            .env("DATABASE_URL", "postgresql://localhost:invalid/postgres")
            .env("GMS_KEY_FILE", &path)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("GMS_KEY_FILE"));
        for bytes in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("private-"));
        }
    }
}

#[test]
fn untrusted_activation_origin_fails_before_connecting_without_echoing_secrets() {
    let output = Command::new(env!("CARGO_BIN_EXE_gms-server"))
        .env("DATABASE_URL", "postgresql://localhost:invalid/postgres")
        .env(
            "GMS_PUBLIC_ORIGIN",
            "https://user:private-marker@media.example.test",
        )
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("GMS_PUBLIC_ORIGIN"));
    for bytes in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("private-marker"));
    }
}

#[test]
fn server_requires_database_configuration() {
    let output = Command::new(env!("CARGO_BIN_EXE_gms-server"))
        .env_remove("DATABASE_URL")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("DATABASE_URL"));
}

#[test]
fn bad_database_url_is_not_printed() {
    let output = Command::new(env!("CARGO_BIN_EXE_gms-server"))
        .env("DATABASE_URL", "invalid://fixture:private-marker@/")
        .output()
        .unwrap();
    assert!(!output.status.success());
    for bytes in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("private-marker"));
    }
}

#[test]
fn invalid_home_networks_stop_startup_before_contacting_the_database() {
    let output = Command::new(env!("CARGO_BIN_EXE_gms-server"))
        .env("DATABASE_URL", "postgresql://localhost:invalid/postgres")
        .env("GMS_HOME_NETWORKS", "0.0.0.0/0,private-marker")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("GMS_HOME_NETWORKS"));
    assert!(!stderr.contains("private-marker"));
}

fn launch_with_worker(root: Option<&str>, socket: Option<&str>) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gms-server"));
    // An invalid port stops startup at the database step without using a service.
    command
        .env_clear()
        .env("DATABASE_URL", "postgresql://localhost:invalid/postgres");
    if let Some(path) = root {
        command.env("GMS_MEDIA_ROOT", path);
    }
    if let Some(path) = socket {
        command.env("GMS_WORKER_SOCKET", path);
    }
    let output = command.output().unwrap();
    assert!(!output.status.success());
    for bytes in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("private-"));
    }
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn incomplete_worker_settings_fail_before_connecting() {
    for (root, socket) in [
        (Some("/private-media"), None),
        (None, Some("/private-run/worker.sock")),
    ] {
        let error = launch_with_worker(root, socket);
        assert!(error.contains("GMS_MEDIA_ROOT") && error.contains("GMS_WORKER_SOCKET"));
    }
}

#[test]
fn invalid_or_overlapping_worker_paths_fail_before_connecting() {
    let root = "/private-media";
    let socket = "/private-run/worker.sock";
    for path in [
        "",
        "/",
        "private-media",
        "/private-media/../dir",
        "/./private-media",
        "/private-media//dir",
    ] {
        assert!(launch_with_worker(Some(path), Some(socket)).contains("GMS_MEDIA_ROOT"));
    }
    let too_long = format!("/private-run/{}", "a".repeat(256));
    for path in [
        "",
        "/",
        "private-worker.sock",
        "/private-run/../worker.sock",
        "/private-run/",
        root,
        "/private-media/run/w.sock",
        &too_long,
    ] {
        assert!(launch_with_worker(Some(root), Some(path)).contains("GMS_WORKER_SOCKET"));
    }
}

#[test]
fn absent_or_offline_worker_does_not_block_database_startup() {
    for (root, socket) in [
        (None, None),
        (
            Some("/private-media"),
            Some("/private-media-run/worker.sock"),
        ),
    ] {
        let error = launch_with_worker(root, socket);
        assert!(error.contains("could not connect to PostgreSQL"));
    }
}
