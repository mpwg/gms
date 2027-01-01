// SPDX-License-Identifier: AGPL-3.0-or-later

//! Library administration. Reading reports never imports or reassigns files.

mod render;

use super::{Browser, browser::Change, reject, view};
use crate::{LibraryRoot, account_status};
use axum::{
    Extension, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use gms_store::{
    artwork::{self, Provider as Art},
    catalog::{self, RootError},
    library_problems,
    library_settings::{self, Settings},
    library_titles,
    metadata::{self, Provider as Text},
};
use sqlx::PgPool;
use uuid::Uuid;

const LIBRARIES: &str = "/admin/libraries";

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/admin/libraries/{library}", get(settings))
        .route("/admin/libraries/{library}/text", post(text))
        .route("/admin/libraries/{library}/artwork", post(images))
        .route("/admin/libraries/{library}/roots/{root}", post(directory))
        .route("/admin/libraries/{library}/titles", get(titles))
        .route("/admin/libraries/{library}/problems", get(problems))
}

async fn load(pool: &PgPool, browser: &Browser, id: Uuid) -> Result<Settings, Response> {
    library_settings::load(pool, browser.session.user_id, id)
        .await
        .map_err(|e| reject(account_status(e)))
}

type Page = Result<Html<String>, Response>;
type Updated = Result<Redirect, Response>;

async fn settings(
    State(pool): State<PgPool>,
    browser: Browser,
    Path(id): Path<Uuid>,
    root: Option<Extension<LibraryRoot>>,
) -> Page {
    let data = load(&pool, &browser, id).await?;
    Ok(render::settings(&browser, &data, root.is_some(), None))
}

signed_form!(TextOrder {
    default_language: String,
    fallbacks: String,
    text_first: String,
    text_second: String
});
signed_form!(ImageOrder {
    art_first: String,
    art_second: String,
    art_third: String
});
signed_form!(Directory {
    path: String,
    generation: i64
});

async fn text(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Change(browser, values): Change<TextOrder>,
) -> Updated {
    let mut providers = Vec::new();
    for name in [&values.text_first, &values.text_second] {
        match name.as_str() {
            "tmdb" => providers.push(Text::Tmdb),
            "tvdb" => providers.push(Text::Tvdb),
            "" if !providers.is_empty() => (),
            _ => return Err(reject(StatusCode::BAD_REQUEST)),
        }
    }
    let fallbacks = if values.fallbacks.trim().is_empty() {
        Vec::new()
    } else {
        values.fallbacks.split(',').map(str::trim).collect()
    };
    metadata::configure(
        &pool,
        browser.session.user_id,
        id,
        values.default_language.trim(),
        &fallbacks,
        &providers,
    )
    .await
    .map_err(|e| reject(crate::metadata::status(e)))?;
    Ok(Redirect::to(&format!("{LIBRARIES}/{id}")))
}

async fn images(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Change(browser, values): Change<ImageOrder>,
) -> Updated {
    let mut providers = Vec::new();
    for (rank, name) in [values.art_first, values.art_second, values.art_third]
        .iter()
        .enumerate()
    {
        if rank > 0 && name.is_empty() {
            continue;
        }
        if rank != providers.len() {
            return Err(reject(StatusCode::BAD_REQUEST));
        }
        providers.push(match name.as_str() {
            "tmdb" => Art::Tmdb,
            "tvdb" => Art::Tvdb,
            "fanart" => Art::Fanart,
            _ => return Err(reject(StatusCode::BAD_REQUEST)),
        });
    }
    artwork::configure(&pool, browser.session.user_id, id, &providers)
        .await
        .map_err(|e| reject(crate::artwork_admin::status(e)))?;
    Ok(Redirect::to(&format!("{LIBRARIES}/{id}")))
}

async fn directory(
    State(pool): State<PgPool>,
    Path((id, root)): Path<(Uuid, Uuid)>,
    boundary: Option<Extension<LibraryRoot>>,
    Change(browser, values): Change<Directory>,
) -> Result<Response, Response> {
    let Some(Extension(boundary)) = boundary else {
        return Err(reject(StatusCode::FORBIDDEN));
    };
    let result = if boundary.permits(std::path::Path::new(&values.path)) {
        catalog::change_root(
            &pool,
            browser.session.user_id,
            id,
            root,
            values.generation,
            &values.path,
        )
        .await
    } else {
        Err(RootError::Invalid)
    };
    let (code, message) = match result {
        Ok(()) => return Ok(Redirect::to(&format!("{LIBRARIES}/{id}")).into_response()),
        Err(RootError::Invalid) => (
            StatusCode::BAD_REQUEST,
            "Choose an existing directory inside the allowed media tree. Symbolic links are not allowed.",
        ),
        Err(RootError::Overlap) => (
            StatusCode::BAD_REQUEST,
            "Choose a directory that does not overlap another media root.",
        ),
        Err(RootError::Stale) => (
            StatusCode::CONFLICT,
            "This root has changed. Check the current directory and submit again.",
        ),
        Err(RootError::Forbidden) => return Err(reject(StatusCode::FORBIDDEN)),
        Err(RootError::NotFound) => return Err(reject(StatusCode::NOT_FOUND)),
        Err(RootError::Database) => return Err(reject(StatusCode::SERVICE_UNAVAILABLE)),
    };
    let current = load(&pool, &browser, id).await?;
    if !current.roots.iter().any(|r| r.id == root) {
        return Err(reject(StatusCode::NOT_FOUND));
    }
    Ok((
        code,
        render::settings(&browser, &current, true, Some((root, message))),
    )
        .into_response())
}

#[derive(serde::Deserialize)]
struct Pagination {
    #[serde(default)]
    offset: i64,
}

async fn titles(
    State(pool): State<PgPool>,
    browser: Browser,
    Path(id): Path<Uuid>,
    Query(page): Query<Pagination>,
) -> Page {
    let config = load(&pool, &browser, id).await?;
    let titles = library_titles::title_page(&pool, browser.session.user_id, id, page.offset)
        .await
        .map_err(|e| reject(account_status(e)))?;
    Ok(render::titles(&browser, &config, &titles, page.offset))
}

async fn problems(
    State(pool): State<PgPool>,
    browser: Browser,
    Path(id): Path<Uuid>,
    Query(page): Query<Pagination>,
) -> Page {
    let config = load(&pool, &browser, id).await?;
    let problems = library_problems::page(&pool, browser.session.user_id, id, page.offset)
        .await
        .map_err(|e| reject(account_status(e)))?;
    Ok(render::problems(&browser, &config, &problems, page.offset))
}
