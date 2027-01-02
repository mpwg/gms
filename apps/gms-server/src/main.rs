// SPDX-License-Identifier: AGPL-3.0-or-later

mod database;

use gms_server::LibraryRoot;
use gms_store::api_keys::MasterKey;
use gms_types::Component;
use sqlx::postgres::PgPoolOptions;
use std::{
    env,
    io::Read,
    net::SocketAddr,
    os::unix::net::SocketAddr as UnixAddress,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};
use tokio::net::TcpListener;
use zeroize::Zeroizing;

pub const COMPONENT: Component = Component::Server;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{}: {message}", COMPONENT.binary_name());
            ExitCode::FAILURE
        }
    }
}

fn master_key() -> Result<Option<Arc<MasterKey>>, &'static str> {
    let Some(path) = env::var_os("GMS_KEY_FILE") else {
        return Ok(None);
    };
    const INVALID: &str = "GMS_KEY_FILE must point to a readable file of exactly 32 bytes";
    let mut file = std::fs::File::open(path).map_err(|_| INVALID)?;
    if !file
        .metadata()
        .is_ok_and(|info| info.is_file() && info.len() == 32)
    {
        return Err(INVALID);
    }
    let mut bytes = Zeroizing::new([0; 32]);
    file.read_exact(&mut *bytes).map_err(|_| INVALID)?;
    Ok(Some(Arc::new(MasterKey::new(*bytes))))
}

// Check the configured names without requiring live media mounts or a worker.
// The worker verifies physical paths when it opens the root and socket.
fn library_root(
    media: Option<&Path>,
    configured: Option<&Path>,
) -> Result<Option<LibraryRoot>, &'static str> {
    let parse = |path: &Path| path.to_str()?.parse::<LibraryRoot>().ok();
    let worker = media
        .map(|path| {
            parse(path).ok_or("GMS_MEDIA_ROOT must be an absolute, normalized media directory path")
        })
        .transpose()?;
    let Some(path) = configured else {
        return Ok(worker);
    };
    let bound = parse(path)
        .ok_or("GMS_LIBRARY_ROOT must be an absolute, normalized UTF-8 directory path")?;
    if worker.is_some_and(|root| !root.permits(path)) {
        return Err("GMS_LIBRARY_ROOT must equal or be inside GMS_MEDIA_ROOT");
    }
    Ok(Some(bound))
}

fn hls(media: Option<&Path>) -> Result<Option<gms_server::Hls>, &'static str> {
    let (root, socket) = match (media, env::var_os("GMS_WORKER_SOCKET")) {
        (None, None) => return Ok(None),
        (Some(root), Some(socket)) => (root, PathBuf::from(socket)),
        _ => return Err("GMS_MEDIA_ROOT and GMS_WORKER_SOCKET must be set together"),
    };
    let absolute = socket
        .to_str()
        .and_then(|s| s.strip_prefix('/'))
        .is_some_and(|s| {
            !s.contains(char::is_control)
                && s.split('/').all(|part| !matches!(part, "" | "." | ".."))
        });
    if !absolute || UnixAddress::from_pathname(&socket).is_err() {
        return Err("GMS_WORKER_SOCKET must be a valid absolute Unix socket path");
    }
    if socket.starts_with(root) || root.starts_with(&socket) {
        return Err("GMS_WORKER_SOCKET must be separate from GMS_MEDIA_ROOT");
    }
    Ok(Some(gms_server::Hls::new(root.to_owned(), socket)))
}

async fn run() -> Result<(), &'static str> {
    let url = database::url()?;
    let listen: SocketAddr = env::var("GMS_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:8096".to_owned())
        .parse()
        .map_err(|_| "GMS_LISTEN must include an IP address and port")?;
    let origin = match env::var("GMS_PUBLIC_ORIGIN") {
        Ok(value) => Some(value.parse::<gms_server::PublicOrigin>()?),
        Err(env::VarError::NotPresent) => None,
        Err(env::VarError::NotUnicode(_)) => return Err("GMS_PUBLIC_ORIGIN must be valid UTF-8"),
    };
    let home = match env::var("GMS_HOME_NETWORKS") {
        Ok(value) => value
            .parse::<gms_server::access::HomeNetworks>()
            .map_err(|_| "GMS_HOME_NETWORKS must list valid home network prefixes")?,
        Err(env::VarError::NotPresent) => Default::default(),
        Err(env::VarError::NotUnicode(_)) => return Err("GMS_HOME_NETWORKS must be valid UTF-8"),
    };
    let media = env::var_os("GMS_MEDIA_ROOT").map(PathBuf::from);
    let configured = env::var_os("GMS_LIBRARY_ROOT").map(PathBuf::from);
    let bound = library_root(media.as_deref(), configured.as_deref())?;
    let hls = hls(media.as_deref())?;
    let fonts = env::var_os("GMS_FALLBACK_FONT_DIR")
        .map(|path| gms_server::FallbackFonts::load(Path::new(&path)))
        .transpose()?;
    let archive = env::var_os("GMS_SUBTITLE_ARCHIVE")
        .map(|path| gms_server::SubtitleArchive::open(Path::new(&path)))
        .transpose()
        .map_err(|_| "could not open GMS_SUBTITLE_ARCHIVE")?;
    let key = master_key()?;
    let oidc = env::var_os("GMS_OIDC_FILE")
        .map(|path| {
            let origin = origin
                .as_ref()
                .ok_or("GMS_OIDC_FILE requires GMS_PUBLIC_ORIGIN")?;
            gms_server::Oidc::from_file(Path::new(&path), origin)
        })
        .transpose()?;
    let pool = PgPoolOptions::new()
        .connect(&url)
        .await
        .map_err(|_| "could not connect to PostgreSQL")?;
    drop(url);
    let app = gms_server::router(pool.clone())
        .await
        .map_err(|_| "could not initialize PostgreSQL")?;
    let app = match oidc {
        Some(oidc) => app.layer(axum::Extension(oidc)),
        None => app,
    };
    let app = match origin {
        Some(origin) => app.layer(axum::Extension(origin)),
        None => app,
    };
    let app = match hls {
        Some(hls) => app.layer(axum::Extension(hls)),
        None => app,
    };
    let app = match fonts {
        Some(fonts) => app.layer(axum::Extension(fonts)),
        None => app,
    };
    let app = match archive {
        Some(archive) => app.layer(axum::Extension(archive)),
        None => app,
    };
    let app = match bound {
        Some(bound) => app.layer(axum::Extension(bound)),
        None => app,
    };
    let app = match env::var_os("GMS_MANAGERS_FILE") {
        Some(path) => {
            if key.is_none() {
                return Err("GMS_MANAGERS_FILE requires GMS_KEY_FILE");
            }
            let managers = gms_server::Managers::start(&pool, Path::new(&path))?;
            app.layer(axum::Extension(managers))
        }
        None => app,
    };
    let app = match key {
        Some(key) => app.layer(axum::Extension(key)),
        None => app,
    };
    let listener = TcpListener::bind(listen)
        .await
        .map_err(|_| "could not bind GMS_LISTEN")?;
    let address = listener
        .local_addr()
        .map_err(|_| "could not read local address")?;
    eprintln!("{} listening on {address}", COMPONENT.binary_name());
    let app = app
        .layer(axum::Extension(address))
        .layer(axum::Extension(home));
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown())
    .await
    .map_err(|_| "HTTP server failed")
}

async fn shutdown() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = term.recv()=>{},
            _ = tokio::signal::ctrl_c()=>{},
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[test]
fn server_uses_shared_binary_name() {
    assert_eq!(COMPONENT.binary_name(), env!("CARGO_BIN_NAME"));
}

#[test]
fn library_root_uses_the_worker_directory_only_when_no_bound_was_set() {
    let media = Path::new("/media");
    let library = Path::new("/media/films");
    assert!(library_root(None, None).unwrap().is_none());
    let fallback = library_root(Some(media), None).unwrap().unwrap();
    assert!(fallback.permits(media));
    assert!(!fallback.permits(Path::new("/other")));
    for root in [None, Some(media)] {
        let configured = library_root(root, Some(library)).unwrap().unwrap();
        assert!(configured.permits(library));
        assert!(!configured.permits(media));
    }
}
