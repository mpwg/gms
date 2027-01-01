// SPDX-License-Identifier: AGPL-3.0-or-later

use std::{
    fs::{self, Permissions},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    process::{Child, Command},
    time::{Duration, Instant},
};

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn program(root: &Path, socket: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gms-transcoder"));
    command
        .env_clear()
        .env("GMS_MEDIA_ROOT", root)
        .env("GMS_WORKER_SOCKET", socket);
    command
}

fn start(mut command: Command, socket: &Path) -> Running {
    let mut process = Running(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while UnixStream::connect(socket).is_err() {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "worker exited without listening"
        );
        assert!(Instant::now() < deadline, "no worker socket");
        std::thread::sleep(Duration::from_millis(10));
    }
    process
}

fn rejected(command: &mut Command) {
    let mut process = Running(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(3);
    while process.0.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "invalid configuration started a worker"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!process.0.wait().unwrap().success());
}

#[test]
fn crash_recovery_reuses_only_an_inactive_private_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
    let socket = dir.join("jobs");
    let root = dir.join("media");
    fs::create_dir(&root).unwrap();
    let first = start(program(&root, &socket), &socket);
    rejected(&mut program(&root, &socket));
    assert!(UnixStream::connect(&socket).is_ok());
    drop(first);
    assert!(socket.exists());
    let _next = start(program(&root, &socket), &socket);
}

#[test]
fn neither_an_exposed_directory_nor_a_database_credential_is_accepted() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let socket = dir.join("jobs");
    let root = dir.join("media");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
    rejected(&mut program(&root, &socket));
    fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
    rejected(program(&root, &socket).env("DATABASE_URL", "private-marker"));
    rejected(program(&root, &socket).env("DATABASE_URL_FILE", "private-file"));
    rejected(program(&root, &socket).env("GMS_OIDC_FILE", "private-provider"));
    rejected(&mut program(&root, &root.join("worker")));
    assert!(!socket.exists());
    fs::write(&socket, b"retain").unwrap();
    rejected(&mut program(&root, &socket));
    assert_eq!(fs::read(&socket).unwrap(), b"retain");
}
