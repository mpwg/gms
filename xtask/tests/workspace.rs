// SPDX-License-Identifier: AGPL-3.0-or-later

use std::env;
use std::fs;
use std::process::Command;

#[test]
fn builds_each_binary_from_an_empty_cache() {
    for name in ["gms-server", "gms-transcoder"] {
        let target = env::temp_dir().join(format!("{name}-{}", std::process::id()));
        fs::create_dir(&target).unwrap();
        let status = Command::new(env!("CARGO"))
            .args([
                "build",
                "--locked",
                "-p",
                name,
                "--bin",
                name,
                "--target-dir",
            ])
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
