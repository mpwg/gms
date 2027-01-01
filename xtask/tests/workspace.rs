// SPDX-License-Identifier: AGPL-3.0-or-later

use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn builds_each_binary_from_an_empty_cache() {
    for name in ["gms-server", "gms-transcoder"] {
        let target = env::temp_dir().join(format!("{name}-{}", std::process::id()));
        fs::create_dir(&target).unwrap();
        let status = Command::new(env!("CARGO"))
            .args(["build", "--locked", "-p", name, "--bin", name])
            .arg("--target-dir")
            .arg(&target)
            .status()
            .unwrap();
        let binary = target
            .join("debug")
            .join(format!("{name}{}", env::consts::EXE_SUFFIX));
        let built = binary.is_file();
        fs::remove_dir_all(&target).unwrap();
        assert!(status.success() && built, "{name}: {status}, {binary:?}");
    }
}

fn write_project(dir: &Path, version: &str) {
    let manifest = format!(
        r#"# SPDX-License-Identifier: AGPL-3.0-or-later

[workspace]

[package]
name = "probe"
version = "0.1.0"
edition = "2024"
license = "AGPL-3.0-or-later"

[dependencies]
local = {{ path = "local", version = "={version}" }}
"#
    );
    let dependency = format!(
        r#"# SPDX-License-Identifier: AGPL-3.0-or-later

[package]
name = "local"
version = "{version}"
edition = "2024"
license = "AGPL-3.0-or-later"
"#
    );
    fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    fs::write(dir.join("local/Cargo.toml"), dependency).unwrap();
}

#[test]
fn locked_build_preserves_lockfile_on_version_change() {
    let dir = env::temp_dir().join(format!("gms-lock-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::create_dir(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join("local/src")).unwrap();
    let header = "// SPDX-License-Identifier: AGPL-3.0-or-later\n";
    fs::write(dir.join("src/lib.rs"), format!("{header}pub use local;\n")).unwrap();
    fs::write(dir.join("local/src/lib.rs"), header).unwrap();

    write_project(&dir, "1.0.0");
    let mut build = Command::new(env!("CARGO"));
    build
        .current_dir(&dir)
        .args(["build", "--offline", "--target-dir", "target"]);
    assert!(build.status().unwrap().success());
    let lock = dir.join("Cargo.lock");
    let before = fs::read(&lock).unwrap();

    write_project(&dir, "2.0.0");
    let result = build.arg("--locked").output().unwrap();
    let after = fs::read(&lock).unwrap();
    fs::remove_dir_all(&dir).unwrap();

    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.code() == Some(101)
            && stderr.contains("cannot update the lock file")
            && stderr.contains("--locked"),
        "{stderr}"
    );
    assert_eq!(before, after);
}
