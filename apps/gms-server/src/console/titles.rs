// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every edit signs the library, item, language, field or image tag and action.

mod render;

use super::{Browser, browser::Change, reject, view};
use axum::{
    Router,
    body::Body,
    extract::{
        Path, Query, State,
        rejection::{PathRejection, QueryRejection},
    },
    http::{Method, StatusCode, header},
    response::{Html, Redirect, Response},
    routing::{get, post},
};
use gms_store::{
    artwork::{self, Kind},
    library_titles::{self, Detail},
    metadata::{self, Field, Translation},
    posters::Format,
};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

const FIELDS: [(Field, &str, &str); 4] = [
    (Field::Title, "title", "Title"),
    (Field::OriginalTitle, "original-title", "Original title"),
    (Field::Overview, "overview", "Description"),
    (Field::Tagline, "tagline", "Tagline"),
];

pub(super) fn routes() -> Router<PgPool> {
    let title = "/admin/libraries/{library}/titles/{item}";
    let image = "/admin/libraries/{library}/titles/{item}/{language}/images/{kind}/{tag}";
    Router::new()
        .route(title, get(detail))
        .route(
            &format!("{title}/{{language}}/text/{{field}}/{{action}}"),
            post(text),
        )
        .route(image, get(preview))
        .route(&format!("{image}/{{action}}"), post(change_image))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Language {
    language: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Lock,
    Unlock,
}

#[derive(Deserialize)]
struct Target {
    library: Uuid,
    item: Uuid,
    language: String,
}

impl Target {
    async fn load(&self, pool: &PgPool, actor: Uuid) -> Result<Detail, Response> {
        library_titles::detail(pool, actor, self.library, self.item, &self.language)
            .await
            .map_err(|error| reject(crate::account_status(error)))
    }

    fn path(&self) -> String {
        format!("/admin/libraries/{}/titles/{}", self.library, self.item)
    }

    fn url(&self, detail: &Detail) -> String {
        format!("{}?language={}", self.path(), detail.language)
    }
}

fn invalid<T>(_: T) -> Response {
    reject(StatusCode::BAD_REQUEST)
}

async fn detail(
    State(pool): State<PgPool>,
    browser: Browser,
    path: Result<Path<(Uuid, Uuid)>, PathRejection>,
    query: Result<Query<Language>, QueryRejection>,
) -> Result<Html<String>, Response> {
    let Path((library, item)) = path.map_err(invalid)?;
    let Query(Language { language }) = query.map_err(invalid)?;
    let target = Target {
        library,
        item,
        language,
    };
    let data = target.load(&pool, browser.session.user_id).await?;
    Ok(Html(view::frame(
        &browser,
        "/admin/libraries",
        &target.url(&data),
        &render::detail(&browser, &target, &data),
    )))
}

#[derive(Deserialize)]
struct TextPath {
    #[serde(flatten)]
    target: Target,
    field: String,
    action: Action,
}

signed_form!(Text { value: Option<String> });

async fn text(
    State(pool): State<PgPool>,
    path: Result<Path<TextPath>, PathRejection>,
    Change(browser, form): Change<Text>,
) -> Result<Redirect, Response> {
    let Path(path) = path.map_err(invalid)?;
    let &(field, _, _) = FIELDS
        .iter()
        .find(|(_, key, _)| *key == path.field)
        .ok_or_else(|| reject(StatusCode::BAD_REQUEST))?;
    let actor = browser.session.user_id;
    let item = path.target.item;
    let data = path.target.load(&pool, actor).await?;
    match (path.action, form.value) {
        (Action::Lock, Some(value)) => {
            let entry = Translation {
                field,
                language: &data.language,
                value: &value,
            };
            metadata::correct(&pool, actor, item, entry).await
        }
        (Action::Unlock, None) if data.fields.iter().any(|f| f.field == field && f.locked) => {
            metadata::unlock(&pool, actor, item, &data.language, field).await
        }
        _ => return Err(reject(StatusCode::BAD_REQUEST)),
    }
    .map_err(|e| reject(crate::metadata::status(e)))?;
    Ok(Redirect::to(&path.target.url(&data)))
}

#[derive(Deserialize)]
#[serde(remote = "Kind", rename_all = "lowercase")]
enum ImageKind {
    Primary,
    Backdrop,
}

#[derive(Deserialize)]
struct ImagePath {
    #[serde(flatten)]
    target: Target,
    #[serde(with = "ImageKind")]
    kind: Kind,
    tag: Uuid,
    action: Option<Action>,
}

signed_form!(Confirm {});

async fn change_image(
    State(pool): State<PgPool>,
    path: Result<Path<ImagePath>, PathRejection>,
    Change(browser, _): Change<Confirm>,
) -> Result<Redirect, Response> {
    let Path(path) = path.map_err(invalid)?;
    let actor = browser.session.user_id;
    let data = path.target.load(&pool, actor).await?;
    let item = path.target.item;
    match path.action {
        Some(Action::Lock) => artwork::lock(&pool, actor, item, path.kind, path.tag).await,
        Some(Action::Unlock) => {
            artwork::unlock_if_current(&pool, actor, item, path.kind, path.tag).await
        }
        None => return Err(reject(StatusCode::BAD_REQUEST)),
    }
    .map_err(|e| reject(crate::artwork_admin::status(e)))?;
    Ok(Redirect::to(&path.target.url(&data)))
}

async fn preview(
    State(pool): State<PgPool>,
    browser: Browser,
    method: Method,
    path: Result<Path<ImagePath>, PathRejection>,
) -> Result<Response, Response> {
    let Path(path) = path.map_err(invalid)?;
    let actor = browser.session.user_id;
    path.target.load(&pool, actor).await?;
    let image = artwork::get(
        &pool,
        actor,
        path.target.item,
        path.kind,
        method == Method::GET,
    )
    .await
    .map_err(|_| reject(StatusCode::SERVICE_UNAVAILABLE))?
    .filter(|image| image.tag == path.tag)
    .ok_or_else(|| reject(StatusCode::NOT_FOUND))?;
    let mime = match image.format {
        Format::Png => "image/png",
        Format::Jpeg => "image/jpeg",
    };
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, image.length)
        .body(Body::from(image.data.unwrap_or_default()))
        .map_err(|_| reject(StatusCode::INTERNAL_SERVER_ERROR))
}
