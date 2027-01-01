// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_types::Component;
use sqlx::postgres::PgPoolOptions;
use std::{env, net::SocketAddr, process::ExitCode};
use tokio::net::TcpListener;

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
    let pool = PgPoolOptions::new()
        .connect(&url)
        .await
        .map_err(|_| "could not connect to PostgreSQL")?;
    let app = gms_server::router(pool)
        .await
        .map_err(|_| "could not initialize PostgreSQL")?;
    let app = match origin {
        Some(origin) => app.layer(axum::Extension(origin)),
        None => app,
    };
    let listener = TcpListener::bind(listen)
        .await
        .map_err(|_| "could not bind GMS_LISTEN")?;
    let address = listener
        .local_addr()
        .map_err(|_| "could not read local address")?;
    eprintln!("{} listening on {address}", COMPONENT.binary_name());
    axum::serve(listener, app.layer(axum::Extension(address)))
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
