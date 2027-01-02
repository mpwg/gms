// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local password changes and administrator-assisted account recovery.

use super::{current, target_user};
use crate::{activation::private, validation};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{RawQuery, State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    middleware::map_response,
    response::{IntoResponse, Response, Result as HttpResult},
    routing::post,
};
use gms_store::activation::{self, ActivationError};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;

pub(crate) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Users/Password", post(change))
        .route("/Users/ForgotPassword", post(forgot))
        .route("/Users/ForgotPassword/Pin", post(pin))
        .route_layer(map_response(private))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct PasswordChange {
    #[serde(alias = "currentPw")]
    current_pw: Option<String>,
    #[serde(alias = "newPw")]
    new_pw: String,
    #[serde(default, alias = "resetPassword")]
    reset_password: bool,
}

async fn change(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<StatusCode> {
    let actor = current(&pool, &headers).await?;
    let target = target_user(query.as_deref(), actor.user_id)?;
    let input: PasswordChange = validation::object(&headers, body, "request")?;
    if input.reset_password {
        // A passwordless login is not an activation flow.
        return Err(validation::invalid(
            json!({"ResetPassword":["Contact an administrator for an activation link."]}),
        )
        .into());
    }
    if input.new_pw.is_empty() {
        return Err(validation::missing("NewPw", false).into());
    }
    match activation::change_password(&pool, &actor, target, input.current_pw, input.new_pw).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(ActivationError::Forbidden) => {
            let reason = if target == actor.user_id {
                "Invalid user or password entered."
            } else {
                "User is not allowed to update the password."
            };
            Err((StatusCode::FORBIDDEN, Json(reason)).into())
        }
        Err(ActivationError::NotFound) => Err(validation::not_found().into()),
        Err(ActivationError::Invalid) => Err(validation::missing("NewPw", false).into()),
        Err(ActivationError::Unavailable) => Err(StatusCode::SERVICE_UNAVAILABLE.into()),
    }
}

#[derive(Deserialize)]
struct Recovery {
    #[serde(rename = "EnteredUsername", alias = "enteredUsername")]
    name: String,
}

#[derive(Deserialize)]
struct Pin {
    #[serde(rename = "Pin", alias = "pin")]
    pin: String,
}

// The local reset provider issues activation links from the admin console.
// These public operations never look up accounts or consume activation links.
async fn forgot(
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<Json<Value>> {
    let input: Recovery = validation::object(&headers, body, "forgotPasswordRequest")?;
    if input.name.trim().is_empty() {
        return Err(validation::missing("EnteredUsername", false).into());
    }
    Ok(Json(json!({"Action":"ContactAdmin"})))
}

async fn pin(headers: HeaderMap, body: Result<Bytes, BytesRejection>) -> HttpResult<Response> {
    let input: Pin = validation::object(&headers, body, "forgotPasswordPinRequest")?;
    if input.pin.trim().is_empty() {
        return Err(validation::missing("Pin", false).into());
    }
    Ok((
        StatusCode::NOT_FOUND,
        [(CONTENT_TYPE, "text/plain")],
        "Error processing request.",
    )
        .into_response())
}
