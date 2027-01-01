// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 Quick Connect. Confirmation is always by the signed-in user.

use axum::{
    Json, Router,
    body::HttpBody,
    extract::{FromRequest, Query, Request, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    middleware::map_response,
    response::{IntoResponse, Response, Result as HttpResult},
    routing::{get, post},
};
use gms_store::{
    quick_connect::{self, Challenge, Client, QuickError},
    sessions::Device,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    authorization::{self, Authorization},
    sessions, validation,
};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/QuickConnect/Enabled", get(async || Json(true)))
        .route("/QuickConnect/Initiate", post(initiate))
        .route("/QuickConnect/Connect", get(check))
        .route("/QuickConnect/Authorize", post(authorize))
        .route("/Users/AuthenticateWithQuickConnect", post(exchange))
        .route_layer(map_response(no_store))
}

async fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct StateDto {
    authenticated: bool,
    secret: String,
    code: String,
    date_added: String,
    app_name: String,
    app_version: String,
    device_id: String,
    device_name: String,
}

impl From<Challenge> for StateDto {
    fn from(value: Challenge) -> Self {
        Self {
            authenticated: value.authenticated,
            secret: value.secret,
            code: value.code,
            date_added: value.date_added,
            app_name: value.app_name,
            app_version: value.app_version,
            device_id: value.device_id,
            device_name: value.device_name,
        }
    }
}

fn error(failure: QuickError) -> Response {
    let status = match failure {
        QuickError::Invalid => StatusCode::BAD_REQUEST,
        QuickError::NotFound => StatusCode::NOT_FOUND,
        QuickError::Forbidden => return StatusCode::FORBIDDEN.into_response(),
        QuickError::Unavailable => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        QuickError::Limited => return StatusCode::TOO_MANY_REQUESTS.into_response(),
    };
    (
        status,
        [(header::CONTENT_TYPE, "text/plain")],
        "Error processing request.",
    )
        .into_response()
}

fn client(auth: &Authorization) -> Result<Client<'_>, QuickError> {
    Ok(Client {
        app_name: auth.client.as_deref().ok_or(QuickError::Invalid)?,
        app_version: auth.version.as_deref().ok_or(QuickError::Invalid)?,
        device: Device {
            id: auth.device_id.as_deref().ok_or(QuickError::Invalid)?,
            name: auth.device.as_deref().ok_or(QuickError::Invalid)?,
        },
    })
}

async fn initiate(State(pool): State<PgPool>, headers: HeaderMap) -> HttpResult<Json<StateDto>> {
    let auth = authorization::parse(&headers)?;
    let challenge = quick_connect::initiate(&pool, client(&auth).map_err(error)?)
        .await
        .map_err(error)?;
    Ok(Json(challenge.into()))
}

#[derive(Deserialize)]
struct Secret {
    #[serde(alias = "Secret")]
    secret: Option<String>,
}

async fn check(
    State(pool): State<PgPool>,
    input: Result<Query<Secret>, QueryRejection>,
) -> HttpResult<Json<StateDto>> {
    let Query(input) = input.map_err(|_| StatusCode::BAD_REQUEST)?;
    let secret = input
        .secret
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| validation::missing("secret", false))?;
    let challenge = quick_connect::state(&pool, &secret).await.map_err(error)?;
    Ok(Json(challenge.into()))
}

#[derive(Deserialize)]
struct Approval {
    #[serde(alias = "Code")]
    code: Option<String>,
    #[serde(rename = "userId", alias = "UserId")]
    user_id: Option<Uuid>,
}

async fn authorize(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    input: Result<Query<Approval>, QueryRejection>,
) -> HttpResult<Json<bool>> {
    let session = sessions::current(&pool, &headers).await?;
    let Query(input) = input.map_err(|_| StatusCode::BAD_REQUEST)?;
    if input.user_id.is_some_and(|id| id != session.user_id) {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let code = input
        .code
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| validation::missing("code", false))?;
    quick_connect::authorize(&pool, &session, &code)
        .await
        .map_err(error)?;
    Ok(Json(true))
}

async fn exchange(State(pool): State<PgPool>, request: Request) -> HttpResult<Json<Value>> {
    let auth = authorization::parse(request.headers())?;
    if request.body().is_end_stream() {
        return Err(validation::missing("request", true).into());
    }
    let Json(input) = Json::<Secret>::from_request(request, &())
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let secret = input
        .secret
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| validation::missing("Secret", false))?;
    let login = quick_connect::exchange(&pool, &secret, client(&auth).map_err(error)?)
        .await
        .map_err(error)?;
    Ok(sessions::login_response(&pool, &auth, login).await?)
}
