// SPDX-License-Identifier: AGPL-3.0-or-later

//! Account mutations available to the owner or an administrator.

use super::{Configuration, current, target_user};
use crate::{account_status, validation};
use axum::{
    Json,
    body::Bytes,
    extract::{
        Path, RawQuery, State,
        rejection::{BytesRejection, PathRejection},
    },
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response, Result as HttpResult},
};
use gms_store::accounts::{self, AccountError, Role};
use serde::Deserialize;
use serde_json::{Map, json};
use sqlx::PgPool;
use uuid::Uuid;

// The provider IDs are required on the wire. This route never applies a
// policy, even for an administrator. Only UpdateUserPolicy can grant access.
#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
struct ProviderIds {
    #[serde(alias = "authenticationProviderId")]
    authentication_provider_id: Option<String>,
    #[serde(alias = "passwordResetProviderId")]
    password_reset_provider_id: Option<String>,
}

impl ProviderIds {
    fn validate(&self) -> HttpResult<()> {
        let mut errors = Map::new();
        for (field, id) in [
            (
                "AuthenticationProviderId",
                self.authentication_provider_id.as_deref(),
            ),
            (
                "PasswordResetProviderId",
                self.password_reset_provider_id.as_deref(),
            ),
        ] {
            if id.is_none_or(|value| value.trim().is_empty()) {
                errors.insert(
                    format!("Policy.{field}"),
                    json!([format!("The {field} field is required.")]),
                );
            }
        }
        if !errors.is_empty() {
            return Err(validation::invalid(errors.into()).into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Update {
    #[serde(alias = "id")]
    id: Option<Uuid>,
    #[serde(alias = "name")]
    name: Option<String>,
    #[serde(alias = "configuration")]
    configuration: Option<Configuration>,
    #[serde(alias = "policy", default)]
    policy: ProviderIds,
}

fn update_error(error: AccountError, denied: &'static str) -> Response {
    match error {
        AccountError::Forbidden => (StatusCode::FORBIDDEN, Json(denied)).into_response(),
        AccountError::Duplicate => (
            StatusCode::BAD_REQUEST,
            [(CONTENT_TYPE, "text/plain")],
            "Error processing request.",
        )
            .into_response(),
        AccountError::NotFound => validation::not_found(),
        AccountError::Invalid => {
            validation::invalid(json!({"$":["Invalid name or configuration."]}))
        }
        other => account_status(other).into_response(),
    }
}

pub(super) async fn update(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let target = target_user(query.as_deref(), actor.user_id)?;
    let dto: Update = validation::object(&headers, body, "updateUser")?;
    dto.policy.validate()?;
    if dto.id.is_some_and(|id| id != target) {
        return Err(validation::invalid(
            json!({"userId":["The profile ID must match the target."]}),
        )
        .into());
    }
    accounts::update_user(
        &pool,
        &actor,
        target,
        dto.name.as_deref(),
        dto.configuration.as_ref(),
    )
    .await
    .map_err(|error| update_error(error, "User update not allowed."))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn configuration(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let target = target_user(query.as_deref(), actor.user_id)?;
    let settings = validation::object(&headers, body, "userConfig")?;
    accounts::update_user(&pool, &actor, target, None, Some(&settings))
        .await
        .map_err(|error| update_error(error, "User configuration update not allowed"))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn delete(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    if actor.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let Path(value) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let target = validation::path_id("userId", &value)?;
    accounts::delete_user(&pool, &actor, target)
        .await
        .map_err(|error| match error {
            AccountError::NotFound => validation::not_found(),
            other => account_status(other).into_response(),
        })?;
    Ok(StatusCode::NO_CONTENT)
}
