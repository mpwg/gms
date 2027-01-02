// SPDX-License-Identifier: AGPL-3.0-or-later

//! An optional read-only subtitle provider on a separate mounted share.
//! Bind preview and import to the same title, cut, file and subtitle bytes.

use super::{
    Format, Sidecar, extension, request, response,
    upload::{self, Administrator},
    verified_open,
};
use crate::{ApiResult, admin, validation};
use axum::{
    Extension, Json, Router,
    extract::{Path, RawQuery, State},
    http::{Method, StatusCode},
    middleware::map_response,
    response::{Response, Result as HttpResult},
    routing::get,
};
use base64ct::Encoding;
use gms_store::{
    media_segments::Source as Identity,
    sessions::Session,
    sources::{self, Source},
    subtitle_uploads,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{io, path::PathBuf};
use uuid::Uuid;

#[derive(Clone)]
pub struct SubtitleArchive {
    root: PathBuf,
    key: (u64, u64),
}

impl SubtitleArchive {
    pub fn open(path: &std::path::Path) -> io::Result<Self> {
        Ok(Self {
            root: path.into(),
            key: gms_files::root_key(path)?,
        })
    }

    fn candidate(
        &self,
        identity: Identity,
        language: &str,
        format: Format,
    ) -> ApiResult<Option<Candidate>> {
        let name = format!("{language}.{}", extension(format));
        let path = PathBuf::from(identity.item.simple().to_string())
            .join(identity.file.simple().to_string())
            .join(&name);
        let Some(bytes) = gms_files::subtitles::archived(&self.root, self.key, &path)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        else {
            return Ok(None);
        };
        if !upload::has_cues(format, &bytes) {
            return Ok(None);
        }
        // This identifier is a version check only. Every operation requires
        // a live administrator and a uniquely assigned, readable video.
        let digest = Sha256::new()
            .chain_update(identity.edition.as_bytes())
            .chain_update(identity.file.as_bytes())
            .chain_update(name.as_bytes())
            .chain_update([0])
            .chain_update(&bytes)
            .finalize();
        let id = format!(
            "{}.{}.{}",
            identity.item.simple(),
            name,
            base64ct::Base64UrlUnpadded::encode_string(&digest)
        );
        Ok(Some(Candidate {
            identity,
            id,
            language: language.into(),
            format,
            bytes,
        }))
    }
}

struct Candidate {
    identity: Identity,
    id: String,
    language: String,
    format: Format,
    bytes: Vec<u8>,
}

impl Candidate {
    fn info(self) -> Value {
        let ext = extension(self.format);
        json!({"Id":self.id,"Name":format!("{}.{ext}",self.language),
            "ProviderName":"Mounted archive","ThreeLetterISOLanguageName":self.language,
            "Format":ext,"IsHashMatch":false,"Forced":false,"HearingImpaired":false})
    }
}

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route(
            "/Items/{item}/RemoteSearch/Subtitles/{value}",
            get(search).post(import),
        )
        .route("/Providers/Subtitles/Subtitles/{id}", get(preview))
        .route_layer(map_response(admin::no_store))
}

fn language(code: &str) -> bool {
    code.len() == 3
        && code.bytes().all(|b| b.is_ascii_lowercase())
        && gms_files::subtitles::language(code)
}

fn perfect_only(query: &str) -> HttpResult<bool> {
    let mut fields = url::form_urlencoded::parse(query.as_bytes())
        .filter(|(k, _)| k.eq_ignore_ascii_case("isPerfectMatch"));
    let Some((_, value)) = fields.next() else {
        return Ok(false);
    };
    if let Ok(only) = value.to_ascii_lowercase().parse::<bool>()
        && fields.next().is_none()
    {
        return Ok(only);
    }
    Err(validation::invalid(json!({"isPerfectMatch":["Expected a boolean."]})).into())
}

async fn primary(pool: &PgPool, actor: &Session, item: Uuid) -> HttpResult<Source> {
    let mut files = sources::primary(pool, actor.user_id, item, None)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let source = files.pop().ok_or_else(validation::not_found)?;
    if !files.is_empty() {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    Ok(source)
}

fn identity(item: Uuid, source: &Source) -> ApiResult<Identity> {
    verified_open(source).ok_or(StatusCode::NOT_FOUND)?;
    Ok(Identity {
        item,
        edition: source.edition_id,
        file: source.id,
    })
}

async fn search(
    Administrator(actor): Administrator,
    State(pool): State<PgPool>,
    Path((raw, lang)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    archive: Option<Extension<SubtitleArchive>>,
) -> HttpResult<Json<Vec<Value>>> {
    let item = validation::path_id("itemId", &raw)?;
    let only = perfect_only(query.as_deref().unwrap_or_default())?;
    let source = primary(&pool, &actor, item).await?;
    let Some(Extension(archive)) = archive else {
        return Ok(Json(vec![]));
    };
    let lang = lang.to_ascii_lowercase();
    // A filename match alone is never evidence of a matching video hash.
    if only || !language(&lang) {
        return Ok(Json(vec![]));
    }
    let found = tokio::task::spawn_blocking(move || {
        let identity = identity(item, &source)?;

        let mut found = Vec::new();
        for kind in [Format::Srt, Format::Ass, Format::WebVtt] {
            if let Some(candidate) = archive.candidate(identity, &lang, kind)? {
                found.push(candidate.info());
            }
        }
        Ok::<_, StatusCode>(found)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    Ok(Json(found))
}

async fn selected(
    pool: &PgPool,
    actor: &Session,
    archive: Option<Extension<SubtitleArchive>>,
    expected: Option<Uuid>,
    id: String,
) -> HttpResult<Candidate> {
    let Extension(archive) = archive.ok_or(StatusCode::NOT_FOUND)?;
    let mut parts = id.split('.');
    let item = parts
        .next()
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or(StatusCode::NOT_FOUND)?;
    if expected.is_some_and(|expected| item != expected) {
        return Err(StatusCode::NOT_FOUND.into());
    }
    let code = parts
        .next()
        .filter(|s| language(s))
        .ok_or(StatusCode::NOT_FOUND)?
        .to_owned();
    let format = parts
        .next()
        .and_then(request::format)
        .filter(|f| *f != Format::Pgs)
        .ok_or(StatusCode::NOT_FOUND)?;
    let source = primary(pool, actor, item).await?;
    Ok(tokio::task::spawn_blocking(move || {
        let identity = identity(item, &source)?;

        archive
            .candidate(identity, &code, format)?
            .filter(|result| result.id == id)
            .ok_or(StatusCode::NOT_FOUND)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??)
}

async fn preview(
    Administrator(actor): Administrator,
    State(pool): State<PgPool>,
    Path(id): Path<String>,
    archive: Option<Extension<SubtitleArchive>>,
    method: Method,
) -> HttpResult<Response> {
    let candidate = selected(&pool, &actor, archive, None, id).await?;
    let mime = match candidate.format {
        Format::Srt => "text/plain; charset=utf-8",
        Format::Ass => "text/x-ssa; charset=utf-8",
        Format::WebVtt => "text/vtt",
        Format::Pgs => return Err(StatusCode::NOT_FOUND.into()),
    };
    Ok(response(method, mime, candidate.bytes)?)
}

async fn import(
    Administrator(actor): Administrator,
    State(pool): State<PgPool>,
    Path((raw, id)): Path<(String, String)>,
    archive: Option<Extension<SubtitleArchive>>,
) -> HttpResult<StatusCode> {
    let item = validation::path_id("itemId", &raw)?;
    let c = selected(&pool, &actor, archive, Some(item), id).await?;
    let track = Sidecar {
        format: c.format,
        language: Some(c.language),
        forced: false,
        hearing_impaired: false,
        default: false,
    };
    subtitle_uploads::insert(&pool, &actor, c.identity, &track, &c.bytes)
        .await
        .map_err(upload::status)?;
    Ok(StatusCode::NO_CONTENT)
}
