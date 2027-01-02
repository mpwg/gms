// SPDX-License-Identifier: AGPL-3.0-or-later

//! Uploads are server data. These routes never write to a media root.

use super::{Format, Sidecar, request, verified_open, webvtt};
use crate::{ApiResult, admin, sessions, validation};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequestParts, Path, State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode, request::Parts},
    middleware::map_response,
    response::Result as HttpResult,
    routing::{delete, post},
};
use base64ct::{Base64, Encoding};
use gms_store::{
    accounts::Role,
    sessions::Session,
    sources,
    subtitle_uploads::{self, Error},
};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;

pub(super) const MAX_TEXT: usize = 8 * 1024 * 1024;
const MAX_REQUEST: usize = MAX_TEXT.div_ceil(3) * 4 + 4096;

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route(
            "/Videos/{item}/Subtitles",
            post(upload).layer(DefaultBodyLimit::max(MAX_REQUEST)),
        )
        .route("/Videos/{item}/Subtitles/{index}", delete(remove))
        .route_layer(map_response(admin::no_store))
}

// Authenticate before reading a potentially large JSON body. The store
// checks this exact login and the administrator role again on commit.
pub(super) struct Administrator(pub(super) Session);

impl FromRequestParts<PgPool> for Administrator {
    type Rejection = StatusCode;
    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> ApiResult<Self> {
        let session = sessions::current(pool, &parts.headers).await?;
        if session.role != Role::Admin {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(Self(session))
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
struct Document {
    #[serde(alias = "format")]
    format: String,
    #[serde(alias = "language")]
    language: String,
    #[serde(alias = "isForced")]
    is_forced: bool,
    #[serde(alias = "isHearingImpaired")]
    is_hearing_impaired: bool,
    #[serde(alias = "data")]
    data: String,
}

impl Document {
    fn validate(self) -> HttpResult<(Sidecar, Vec<u8>)> {
        let mut errors = json!({});
        for (key, value) in [
            ("Format", &self.format),
            ("Language", &self.language),
            ("Data", &self.data),
        ] {
            if value.trim().is_empty() {
                errors[key] = json!([format!("The {key} field is required.")]);
            }
        }
        if errors != json!({}) {
            return Err(validation::invalid(errors).into());
        }
        let format = request::format(&self.format)
            .filter(|f| *f != Format::Pgs)
            .ok_or(StatusCode::BAD_REQUEST)?;
        let bytes = Base64::decode_vec(&self.data).map_err(|_| StatusCode::BAD_REQUEST)?;
        if bytes.len() > MAX_TEXT {
            return Err(StatusCode::PAYLOAD_TOO_LARGE.into());
        }
        if !has_cues(format, &bytes) {
            return Err(StatusCode::BAD_REQUEST.into());
        }
        let track = Sidecar {
            format,
            language: Some(self.language.to_ascii_lowercase()),
            forced: self.is_forced,
            hearing_impaired: self.is_hearing_impaired,
            default: false,
        };
        Ok((track, bytes))
    }
}

// Validate every event before storing the exact original payload.
pub(super) fn has_cues(format: Format, bytes: &[u8]) -> bool {
    webvtt::render(format, bytes, webvtt::Window::default())
        .is_ok_and(|text| text.windows(5).any(|s| s == b" --> "))
}

pub(super) fn status(error: Error) -> StatusCode {
    match error {
        Error::Forbidden => StatusCode::FORBIDDEN,
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::Database => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn upload(
    Administrator(actor): Administrator,
    State(pool): State<PgPool>,
    Path(raw): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<StatusCode> {
    let item = validation::path_id("itemId", &raw)?;
    let (track, bytes) = tokio::task::spawn_blocking(move || {
        let document: Document = validation::object(&headers, body, "uploadSubtitleDto")?;
        document.validate()
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    let mut files = sources::primary(&pool, actor.user_id, item, None)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let source = files.pop().ok_or(StatusCode::NOT_FOUND)?;
    if !files.is_empty() {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    let identity = gms_store::media_segments::Source {
        item,
        edition: source.edition_id,
        file: source.id,
    };
    tokio::task::spawn_blocking(move || verified_open(&source).map(|_| ()))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;
    subtitle_uploads::insert(&pool, &actor, identity, &track, &bytes)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    Administrator(actor): Administrator,
    State(pool): State<PgPool>,
    Path((raw, index)): Path<(String, String)>,
) -> HttpResult<StatusCode> {
    let item = validation::path_id("itemId", &raw)?;
    let index = index
        .parse::<i32>()
        .map_err(|_| validation::invalid(json!({"index":["Expected a subtitle index."]})))?;
    subtitle_uploads::remove(&pool, &actor, item, index)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}
