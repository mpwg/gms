// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin-compatible HTTP endpoints backed by PostgreSQL.

pub mod access;
mod activation;
mod admin;
mod api_keys;
mod artwork_admin;
mod authorization;
mod bitrate_test;
mod browse;
mod browser;
mod console;
mod devices;
mod direct;
mod display_preferences;
mod fallback_fonts;
mod hls;
mod identification;
mod image_upload;
mod library_root;
mod limits;
mod manager_client;
mod managers;
mod metadata;
mod next_up;
mod oidc;
mod playback;
mod playlist;
mod policy;
mod posters;
mod progress;
mod provider_art;
mod provider_text;
pub mod providers;
mod quick_connect;
mod sessions;
mod startup;
mod sync_play;
mod tvdb_art;
mod user_data;
mod user_images;
mod validation;
pub mod worker;

pub use activation::PublicOrigin;
pub use fallback_fonts::FallbackFonts;
pub use hls::Hls;
pub use library_root::LibraryRoot;
pub use managers::Managers;
pub use oidc::Oidc;
pub use playback::SubtitleArchive;

use axum::{
    Router,
    http::{HeaderValue, StatusCode, header::CONTENT_TYPE},
    middleware::map_response,
    response::Response,
    routing::{get, post},
};
use gms_store::accounts::AccountError;
use sqlx::PgPool;

type ApiResult<T> = Result<T, StatusCode>;

pub async fn router(pool: PgPool) -> Result<Router, sqlx::Error> {
    gms_store::initialize(&pool).await?;
    Ok(Router::new()
        .route(
            "/System/Info",
            get(startup::info).layer(map_response(admin::no_store)),
        )
        .route("/System/Info/Public", get(startup::public))
        .route("/System/Configuration", get(startup::system_configuration))
        .route("/Users/AuthenticateByName", post(sessions::authenticate))
        .route("/Users/Me", get(sessions::profile))
        .route("/Users/New", post(sessions::create_user))
        .route("/Sessions/Logout", post(sessions::logout))
        .route(
            "/Playback/BitrateTest",
            get(bitrate_test::probe).layer(map_response(admin::no_store)),
        )
        .route(
            "/Startup/Configuration",
            get(startup::configuration).post(startup::configure),
        )
        .route(
            "/Startup/User",
            get(startup::first_user).post(startup::setup),
        )
        .route("/Startup/FirstUser", get(startup::first_user))
        .route("/Startup/RemoteAccess", post(startup::remote))
        .route("/Startup/Complete", post(startup::complete))
        .merge(activation::routes())
        .merge(api_keys::routes())
        .merge(artwork_admin::routes())
        .merge(browse::routes(&pool))
        .merge(console::routes())
        .merge(devices::routes())
        .merge(display_preferences::routes())
        .merge(fallback_fonts::routes())
        .merge(identification::routes())
        .merge(limits::routes())
        .merge(managers::routes())
        .merge(metadata::routes())
        .merge(oidc::routes())
        .merge(playback::routes())
        .merge(policy::routes())
        .merge(progress::routes())
        .merge(quick_connect::routes())
        .merge(sessions::active::routes())
        .merge(sessions::directory::routes())
        .merge(sessions::password::routes())
        .merge(sync_play::routes())
        .merge(user_data::routes())
        .merge(user_images::routes())
        .layer(axum::Extension(sessions::Connections::default()))
        .layer(map_response(jellyfin_content_type))
        .with_state(pool))
}

async fn jellyfin_content_type(mut response: Response) -> Response {
    if response
        .headers()
        .get(CONTENT_TYPE)
        .is_some_and(|value| value == "application/json")
    {
        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
    }
    response
}

fn account_status(error: AccountError) -> StatusCode {
    match error {
        AccountError::AlreadyConfigured => StatusCode::UNAUTHORIZED,
        AccountError::Forbidden => StatusCode::FORBIDDEN,
        AccountError::Invalid | AccountError::Duplicate => StatusCode::BAD_REQUEST,
        AccountError::NotFound => StatusCode::NOT_FOUND,
        AccountError::Database(_) | AccountError::Credentials(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}
