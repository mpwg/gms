// SPDX-License-Identifier: AGPL-3.0-or-later

//! GMS metadata preferences and administration.

use axum::{
    Json, Router,
    extract::{Path, Request, State, rejection::PathRejection},
    http::StatusCode,
    middleware::map_response,
    routing::{get, post},
};
use gms_store::metadata::{self, Error, Field, Provider, Translation};
use serde::{Deserialize, Deserializer, Serialize, de::IntoDeserializer};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    ApiResult,
    admin::{Admin, no_store, object},
    sessions,
};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Admin/Libraries/{libraryId}/TextPolicy", post(configure))
        .route("/Gms/Preferences/MetadataLanguage", post(preference))
        .route("/Admin/Items/{itemId}/Text", get(fields).post(correct))
        .route("/Admin/Items/{itemId}/Text/Unlock", post(unlock))
        .route_layer(map_response(no_store))
}

pub(super) fn status(error: Error) -> StatusCode {
    match error {
        Error::Forbidden => StatusCode::FORBIDDEN,
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::Database => StatusCode::SERVICE_UNAVAILABLE,
    }
}

type Target = Result<Path<Uuid>, PathRejection>;

fn id(path: Target) -> ApiResult<Uuid> {
    path.map(|Path(id)| id).map_err(|_| StatusCode::BAD_REQUEST)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Policy {
    default_language: String,
    fallbacks: Vec<String>,
    providers: Vec<String>,
}

async fn configure(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    path: Target,
    request: Request,
) -> ApiResult<StatusCode> {
    let library = id(path)?;
    let policy: Policy = object(request).await?;
    let fallbacks: Vec<_> = policy.fallbacks.iter().map(String::as_str).collect();
    let providers = policy
        .providers
        .iter()
        .map(|name| match name.as_str() {
            "tmdb" => Ok(Provider::Tmdb),
            "tvdb" => Ok(Provider::Tvdb),
            _ => Err(StatusCode::BAD_REQUEST),
        })
        .collect::<ApiResult<Vec<_>>>()?;
    metadata::configure(
        &pool,
        actor,
        library,
        &policy.default_language,
        &fallbacks,
        &providers,
    )
    .await
    .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Preference {
    // Missing must be rejected. An explicit null restores the library default.
    #[serde(deserialize_with = "Option::deserialize")]
    language: Option<String>,
}

async fn preference(State(pool): State<PgPool>, request: Request) -> ApiResult<StatusCode> {
    let actor = sessions::current(&pool, request.headers())
        .await
        .map_err(|code| match code {
            StatusCode::INTERNAL_SERVER_ERROR => StatusCode::SERVICE_UNAVAILABLE,
            other => other,
        })?
        .user_id;
    let input: Preference = object(request).await?;
    metadata::set_language(&pool, actor, input.language.as_deref())
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Field")]
enum TextField {
    Title,
    Overview,
    OriginalTitle,
    Tagline,
}

// Require the string spelling, excluding Serde's alternate object form.
fn field<'de, D: Deserializer<'de>>(input: D) -> Result<Field, D::Error> {
    TextField::deserialize(String::deserialize(input)?.into_deserializer())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Correction {
    language: String,
    #[serde(deserialize_with = "field")]
    field: Field,
    value: String,
}

async fn correct(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    path: Target,
    request: Request,
) -> ApiResult<StatusCode> {
    let item = id(path)?;
    let input: Correction = object(request).await?;
    let entry = Translation {
        language: &input.language,
        field: input.field,
        value: &input.value,
    };
    metadata::correct(&pool, actor, item, entry)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Release {
    language: String,
    #[serde(deserialize_with = "field")]
    field: Field,
}

async fn unlock(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    path: Target,
    request: Request,
) -> ApiResult<StatusCode> {
    let item = id(path)?;
    let input: Release = object(request).await?;
    metadata::unlock(&pool, actor, item, &input.language, input.field)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Selected {
    language: String,
    #[serde(with = "TextField")]
    field: Field,
    value: String,
    source: String,
    locked: bool,
    updated_at: String,
}

async fn fields(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    path: Target,
) -> ApiResult<Json<Vec<Selected>>> {
    let rows = metadata::fields(&pool, actor, id(path)?)
        .await
        .map_err(status)?;
    Ok(Json(
        rows.into_iter()
            .map(|row| Selected {
                language: row.language,
                field: row.field,
                value: row.value,
                source: row.source,
                locked: row.locked,
                updated_at: row.updated_at,
            })
            .collect(),
    ))
}
