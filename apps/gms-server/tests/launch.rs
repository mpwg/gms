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
