// SPDX-License-Identifier: AGPL-3.0-or-later

//! Start the standalone worker without server credentials or a database.
//! Resolve Cargo's binary paths instead of assuming a target directory.

use std::{
    fs::{self, Permissions},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::OnceLock,
    time::{Duration, Instant},
};

fn binaries() -> &'static (PathBuf, PathBuf) {
    static BINARIES: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    BINARIES.get_or_init(|| {
        let output = Command::new(env!("CARGO"))
            .env("CARGO_INCREMENTAL", "0")
            .args([
                "build",
                "--locked",
                "--offline",
                "--message-format=json-render-diagnostics",
                "-p",
                "xtask",
                "--bin",
                "remux_fixture",
                "-p",
                "gms-transcoder",
                "--bin",
                "gms-transcoder",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let paths = String::from_utf8(output.stdout).unwrap();
        let executable = |name: &str| {
            paths
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .filter(|value| value["target"]["name"] == name)
                .find_map(|value| value["executable"].as_str().map(PathBuf::from))
                .unwrap()
        };
        (executable("gms-transcoder"), executable("remux_fixture"))
    })
}

pub fn fixture() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Pulses.mkv");
    assert!(
        Command::new(&binaries().1)
            .arg(&path)
            .env_clear()
            .status()
            .unwrap()
            .success()
    );
    fs::read(path).unwrap()
}

pub struct Running {
    child: Child,
    socket: PathBuf,
    _dir: tempfile::TempDir,
}

impl Running {
    pub fn start(root: &Path) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
        let socket = dir.path().canonicalize().unwrap().join("worker");
        let child = Command::new(&binaries().0)
            .env_clear()
            .env("GMS_MEDIA_ROOT", root)
            .env("GMS_WORKER_SOCKET", &socket)
            .spawn()
            .unwrap();
        let mut service = Self {
            child,
            socket,
            _dir: dir,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while UnixStream::connect(&service.socket).is_err() {
            assert!(
                service.child.try_wait().unwrap().is_none(),
                "worker exited early"
            );
            assert!(Instant::now() < deadline, "no worker socket");
            std::thread::sleep(Duration::from_millis(10));
        }
        service
    }

    pub fn socket(&self) -> PathBuf {
        self.socket.clone()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
