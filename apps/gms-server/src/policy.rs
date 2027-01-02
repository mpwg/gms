// SPDX-License-Identifier: AGPL-3.0-or-later

//! The supported subset of Jellyfin's UpdateUserPolicy operation.

use axum::{
    Router,
    body::Bytes,
    extract::{
        Path, State,
        rejection::{BytesRejection, PathRejection},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response, Result as HttpResult},
    routing::post,
};
use gms_store::{
    accounts::Role,
    policy::{self, Grants, SyncPlayAccess, Update},
};
use serde::{Deserialize, Deserializer, de::IntoDeserializer};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{ApiResult, account_status, sessions, validation};

pub fn routes() -> Router<PgPool> {
    Router::new().route("/Users/{userId}/Policy", post(update))
}

fn policy_error(status: StatusCode) -> Response {
    match status {
        StatusCode::BAD_REQUEST => validation::invalid(json!({"newPolicy":["Invalid policy."]})),
        StatusCode::NOT_FOUND => validation::not_found(),
        _ => status.into_response(),
    }
}

// Ignoring an unknown restriction could grant more permissions than requested.
// Accept the fixed provider and device fields returned by our own profiles.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Policy {
    #[serde(alias = "isAdministrator")]
    is_administrator: Option<bool>,
    #[serde(alias = "isDisabled")]
    is_disabled: Option<bool>,
    #[serde(alias = "isHidden")]
    is_hidden: Option<bool>,
    #[serde(alias = "enableContentDownloading")]
    enable_content_downloading: Option<bool>,
    #[serde(alias = "enableVideoPlaybackTranscoding")]
    enable_video_playback_transcoding: Option<bool>,
    #[serde(
        default,
        alias = "syncPlayAccess",
        deserialize_with = "sync_play_access"
    )]
    sync_play_access: Option<SyncPlayAccess>,
    #[serde(alias = "enableAllFolders")]
    enable_all_folders: Option<bool>,
    #[serde(alias = "enabledFolders")]
    enabled_folders: Option<Vec<Uuid>>,
    #[serde(alias = "enableAllDevices")]
    enable_all_devices: Option<bool>,
    #[serde(alias = "authenticationProviderId")]
    authentication_provider_id: Option<String>,
    #[serde(alias = "passwordResetProviderId")]
    password_reset_provider_id: Option<String>,
}

// Only omission preserves the existing restriction. An explicit value must
// be a string, never null or an externally tagged enum object.
fn sync_play_access<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<SyncPlayAccess>, D::Error> {
    let value = String::deserialize(input)?;
    SyncPlayAccess::deserialize(value.into_deserializer()).map(Some)
}

impl Policy {
    fn changes(self) -> ApiResult<Update> {
        if self.enable_all_devices == Some(false)
            || self.is_hidden == Some(false)
            || [
                self.authentication_provider_id,
                self.password_reset_provider_id,
            ]
            .into_iter()
            .flatten()
            .any(|id| id != sessions::LOCAL_PROVIDER)
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let grants = match (self.enable_all_folders, self.enabled_folders) {
            (None, None) => None,
            (all, ids) => Some(Grants {
                all_current: all.unwrap_or(false),
                ids: ids.unwrap_or_default(),
            }),
        };
        Ok(Update {
            role: self
                .is_administrator
                .map(|admin| if admin { Role::Admin } else { Role::User }),
            enabled: self.is_disabled.map(|disabled| !disabled),
            enable_content_downloading: self.enable_content_downloading,
            enable_video_playback_transcoding: self.enable_video_playback_transcoding,
            sync_play_access: self.sync_play_access,
            grants,
        })
    }
}

async fn update(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    target: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<StatusCode> {
    let actor = sessions::current(&pool, &headers).await?;
    // Deny non-administrators before exposing validation results. The store
    // rechecks the role under lock before changing the target.
    if actor.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let Path(target) = target.map_err(|_| StatusCode::BAD_REQUEST)?;
    let target = validation::path_id("userId", &target)?;
    let policy: Policy = validation::object(&headers, body, "newPolicy")?;
    let changes = policy.changes().map_err(policy_error)?;
    policy::update(&pool, actor.user_id, target, changes)
        .await
        .map_err(|error| policy_error(account_status(error)))?;
    Ok(StatusCode::NO_CONTENT)
}
