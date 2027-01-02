// SPDX-License-Identifier: AGPL-3.0-or-later

use sqlx::PgPool;
use uuid::Uuid;

pub mod accounts;
pub mod activation;
pub mod active_sessions;
pub mod administration;
pub mod api_keys;
pub mod artwork;
pub mod browse;
mod candidates;
pub mod catalog;
pub mod client_profile;
pub mod collections;
pub mod devices;
pub mod display_preferences;
mod episode_slot;
pub mod identification;
pub mod inventory;
pub mod library_problems;
pub mod library_scan;
pub mod library_settings;
pub mod library_titles;
pub mod limits;
pub mod managed;
pub mod managed_lookup;
pub mod media_segments;
pub mod metadata;
pub mod migration;
pub mod next_up;
pub mod oidc;
pub mod overview;
pub mod parts;
pub mod playlists;
pub mod policy;
pub mod posters;
pub mod progress;
pub mod quick_connect;
pub mod resume;
pub mod scan;
pub mod server_settings;
pub mod session_control;
pub mod session_members;
pub mod sessions;
pub mod sidecars;
pub mod slots;
pub mod sources;
pub mod startup;
pub mod subtitle_uploads;
pub mod sync_play;
pub mod user_changes;
pub mod user_configuration;
pub mod user_data;
pub mod user_images;

/// Apply pending migrations and return the identity shared by every server restart.
pub async fn initialize(pool: &PgPool) -> Result<Uuid, sqlx::Error> {
    sqlx::migrate!().run(pool).await?;
    sqlx::query_scalar("SELECT id FROM server_identity")
        .fetch_one(pool)
        .await
}
