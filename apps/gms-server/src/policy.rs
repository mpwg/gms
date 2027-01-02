// SPDX-License-Identifier: AGPL-3.0-or-later

//! The supported subset of Jellyfin's UpdateUserPolicy operation.

use axum::{
    Json, Router,
    extract::{
        Path, State,
        rejection::{JsonRejection, PathRejection},
    },
    http::{HeaderMap, StatusCode},
    middleware::map_response,
    response::{IntoResponse, Response},
    routing::post,
};
use gms_store::{
    accounts::Role,
    policy::{self, Grants, Update},
};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{ApiResult, account_status, sessions};

pub fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Users/{userId}/Policy", post(update))
        .route_layer(map_response(policy_error))
}

async fn policy_error(response: Response) -> Response {
    let status = response.status();
    match status {
        StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN => (
            status,
            Json(json!({"status": status.as_u16(), "title": status.canonical_reason()})),
        )
            .into_response(),
        _ => response,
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
    #[serde(alias = "enableContentDownloading")]
    enable_content_downloading: Option<bool>,
    #[serde(alias = "enableVideoPlaybackTranscoding")]
    enable_video_playback_transcoding: Option<bool>,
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

impl Policy {
    fn changes(self) -> ApiResult<Update> {
        if self.enable_all_devices == Some(false)
            || [
                self.authentication_provider_id,
                self.password_reset_provider_id,
            ]
            .into_iter()
            .flatten()
            .any(|id| id != "Gms.Local")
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
            grants,
        })
    }
}

async fn update(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    target: Result<Path<Uuid>, PathRejection>,
    body: Result<Json<Policy>, JsonRejection>,
) -> ApiResult<StatusCode> {
    let actor = sessions::current(&pool, &headers).await?;
    // Deny non-administrators before exposing validation results. The store
    // rechecks the role under lock before changing the target.
    if actor.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    let Path(target) = target.map_err(|_| StatusCode::BAD_REQUEST)?;
    let Json(policy) = body.map_err(|_| StatusCode::BAD_REQUEST)?;
    policy::update(&pool, actor.user_id, target, policy.changes()?)
        .await
        .map_err(account_status)?;
    Ok(StatusCode::NO_CONTENT)
}
