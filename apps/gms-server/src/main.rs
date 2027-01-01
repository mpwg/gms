// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::api_keys::MasterKey;
use gms_types::Component;
use sqlx::postgres::PgPoolOptions;
use std::{env, io::Read, net::SocketAddr, process::ExitCode, sync::Arc};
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

async fn run() -> Result<(), &'static str> {
    let url = env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
    if !url.starts_with("postgresql://") && !url.starts_with("postgres://") {
        return Err("DATABASE_URL must be a PostgreSQL connection URL");
    }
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
    let key = master_key()?;
    let pool = PgPoolOptions::new()
        .connect(&url)
        .await
        .map_err(|_| "could not connect to PostgreSQL")?;
    let app = gms_server::router(pool.clone())
        .await
        .map_err(|_| "could not initialize PostgreSQL")?;
    let app = match origin {
        Some(origin) => app.layer(axum::Extension(origin)),
        None => app,
    };
    let app = match env::var_os("GMS_MANAGERS_FILE") {
        Some(path) => {
            if key.is_none() {
                return Err("GMS_MANAGERS_FILE requires GMS_KEY_FILE");
            }
            let managers = gms_server::Managers::start(&pool, std::path::Path::new(&path))?;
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
