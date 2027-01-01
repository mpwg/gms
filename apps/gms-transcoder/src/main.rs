// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_transcoder::{engine::Engine, router};
use gms_types::Component;
use std::{
    env,
    fs::{self, File},
    io,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};
use tokio::net::{UnixListener, UnixStream};

pub const COMPONENT: Component = Component::Transcoder;

fn configured(key: &'static str) -> Result<PathBuf, &'static str> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(key)
}

fn physical(path: &Path) -> bool {
    path.canonicalize().is_ok_and(|canonical| canonical == path)
}

// Hold an exclusive lock on the private directory through the entire server
// lifetime. A crash releases the lock but can leave a stale socket on disk.
async fn listen(socket: &Path, root: &Path) -> io::Result<(UnixListener, File)> {
    let directory = socket.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if !physical(directory)
        || directory.starts_with(root)
        || directory.metadata()?.permissions().mode() & 0o777 != 0o700
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let lock = File::open(directory)?;
    lock.try_lock().map_err(|_| io::ErrorKind::AddrInUse)?;
    if let Ok(existing) = socket.symlink_metadata() {
        if !existing.file_type().is_socket()
            || !matches!(UnixStream::connect(socket).await,
            Err(ref error) if error.kind()==io::ErrorKind::ConnectionRefused)
        {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        fs::remove_file(socket)?;
    }
    Ok((UnixListener::bind(socket)?, lock))
}

async fn run() -> Result<(), &'static str> {
    if [
        "DATABASE_URL",
        "DATABASE_URL_FILE",
        "GMS_KEY_FILE",
        "GMS_MANAGERS_FILE",
        "GMS_OIDC_FILE",
    ]
    .iter()
    .any(|key| env::var_os(key).is_some())
    {
        return Err("server credentials are not allowed in the worker");
    }
    let root = configured("GMS_MEDIA_ROOT")?;
    if !physical(&root) || root.parent().is_none() || gms_files::root_key(&root).is_err() {
        return Err("GMS_MEDIA_ROOT must be a physical media directory");
    }
    let socket = configured("GMS_WORKER_SOCKET")?;
    let (listener, _lock) = listen(&socket, &root)
        .await
        .map_err(|_| "GMS_WORKER_SOCKET requires an unused socket path in a private directory")?;
    let engine = Engine::new(root);
    let server = axum::serve(listener, router(engine.clone()));
    let maintenance = async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            engine.reap().await;
        }
    };
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|_| "cannot handle shutdown")?;
    let result = tokio::select! {
        result = server => result.map_err(|_| "worker listener stopped"),
        _ = maintenance => Err("job maintenance stopped"),
        _ = term.recv() => Ok(()),
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    let _ = fs::remove_file(socket);
    result
}

#[tokio::main]
async fn main() -> ExitCode {
    if let Err(message) = run().await {
        eprintln!("{}: {message}", COMPONENT.binary_name());
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[test]
fn transcoder_uses_shared_binary_name() {
    assert_eq!(COMPONENT.binary_name(), env!("CARGO_BIN_NAME"));
}
