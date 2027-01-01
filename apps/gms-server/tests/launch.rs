// SPDX-License-Identifier: AGPL-3.0-or-later

use std::process::Command;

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
