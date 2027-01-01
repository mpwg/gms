// SPDX-License-Identifier: AGPL-3.0-or-later

//! Refresh a known catalog item from an administrator's metadata sources.

use gms_store::{
    artwork,
    catalog::ItemKind,
    metadata::{self, Provider, Translation},
};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{provider_art, provider_text, tvdb_art};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSource<'a> {
    Tmdb,
    Tvdb { language: &'a str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Tmdb(String),
    Tvdb(String),
    Fanart(String),
    TmdbImage(String),
    TvdbImage(String),
    FanartImage(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unavailable;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    Invalid,
    Unsupported,
    Unavailable,
    Storage,
    Missing,
}

impl From<metadata::Error> for Error {
    fn from(error: metadata::Error) -> Self {
        match error {
            metadata::Error::Forbidden => Self::Forbidden,
            metadata::Error::Invalid => Self::Invalid,
            metadata::Error::Database => Self::Storage,
        }
    }
}

impl From<provider_text::Error> for Error {
    fn from(_: provider_text::Error) -> Self {
        Self::Invalid
    }
}

impl From<artwork::Error> for Error {
    fn from(error: artwork::Error) -> Self {
        match error {
            artwork::Error::Forbidden => Self::Forbidden,
            artwork::Error::Invalid => Self::Invalid,
            artwork::Error::Database => Self::Storage,
        }
    }
}

impl From<provider_art::Error> for Error {
    fn from(_: provider_art::Error) -> Self {
        Self::Invalid
    }
}

async fn read(
    fetch: &mut impl AsyncFnMut(Request) -> Result<Vec<u8>, Unavailable>,
    request: Request,
) -> Result<Vec<u8>, Error> {
    let bytes = fetch(request).await.map_err(|_| Error::Unavailable)?;
    if bytes.len() > 2 * 1024 * 1024 {
        return Err(Error::Invalid);
    }
    Ok(bytes)
}

/// Obtain the provider ID from trusted catalog records. The transport must
/// limit response bytes while reading and return only complete successes.
/// The store checks the binding again before publishing the response.
pub async fn refresh_text(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    source: TextSource<'_>,
    mut fetch: impl AsyncFnMut(Request) -> Result<Vec<u8>, Unavailable>,
) -> Result<(), Error> {
    let provider = match source {
        TextSource::Tmdb => Provider::Tmdb,
        TextSource::Tvdb { .. } => Provider::Tvdb,
    };
    let metadata::Target { id, kind } = metadata::target(pool, actor, item, provider).await?;
    let fields = match source {
        TextSource::Tmdb => {
            let collection = match kind {
                ItemKind::Movie => "movie",
                ItemKind::Series => "tv",
                // TMDB nests these routes under the parent series. The
                // episode's own ID is insufficient to construct that path.
                ItemKind::Episode | ItemKind::Season => return Err(Error::Unsupported),
            };
            let bytes = read(
                &mut fetch,
                Request::Tmdb(format!("/3/{collection}/{id}/translations")),
            )
            .await?;
            provider_text::tmdb(kind, id, &bytes)?
        }
        TextSource::Tvdb { language } => {
            let collection = match kind {
                ItemKind::Movie => "movies",
                ItemKind::Series => "series",
                ItemKind::Episode => "episodes",
                ItemKind::Season => return Err(Error::Unsupported),
            };
            let codes = read(&mut fetch, Request::Tvdb("/v4/languages".into())).await?;
            let code = provider_text::tvdb_language(language, &codes)?;
            let bytes = read(
                &mut fetch,
                Request::Tvdb(format!("/v4/{collection}/{id}/translations/{code}")),
            )
            .await?;
            provider_text::tvdb(kind, id, &code, language, &bytes)?
        }
    };
    let values: Vec<_> = fields
        .iter()
        .map(|text| Translation {
            field: text.field,
            language: &text.language,
            value: &text.value,
        })
        .collect();
    metadata::ingest_identified(pool, actor, item, provider, id, &values).await?;
    Ok(())
}

/// Refresh a single image. The provider order within a language is stable.
/// Missing categories and failed downloads leave the previous selection intact.
pub async fn refresh_image(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    source: artwork::Provider,
    image_kind: artwork::Kind,
    language: Option<&str>,
    mut fetch: impl AsyncFnMut(Request) -> Result<Vec<u8>, Unavailable>,
) -> Result<(), Error> {
    use artwork::Provider::{Fanart, Tmdb, Tvdb};
    let metadata::Target { id, kind } = artwork::target(pool, actor, item, source).await?;
    let movie = match kind {
        ItemKind::Movie => true,
        ItemKind::Series => false,
        _ => return Err(Error::Unsupported),
    };
    let assets = match source {
        Tmdb => {
            let category = if movie { "movie" } else { "tv" };
            let data = read(
                &mut fetch,
                Request::Tmdb(format!("/3/{category}/{id}/images")),
            )
            .await?;
            provider_art::tmdb(kind, id, &data)?
        }
        Tvdb => {
            let category = if movie { "movies" } else { "series" };
            let types = read(&mut fetch, Request::Tvdb("/v4/artwork/types".into())).await?;
            let data = read(
                &mut fetch,
                Request::Tvdb(format!("/v4/{category}/{id}/extended")),
            )
            .await?;
            tvdb_art::tvdb(kind, id, &data, &types)?
        }
        Fanart => {
            let category = if movie { "movies" } else { "tv" };
            let data = read(
                &mut fetch,
                Request::Fanart(format!("/v3.2/{category}/{id}")),
            )
            .await?;
            provider_art::fanart(kind, id, &data)?
        }
    };
    let mut preferred = language.map(str::to_ascii_lowercase);
    if source == Tvdb
        && let Some(short) = &preferred
        && short.len() == 2
        && assets
            .iter()
            .any(|a| a.kind == image_kind && a.language.is_some())
    {
        let codes = read(&mut fetch, Request::Tvdb("/v4/languages".into())).await?;
        preferred = Some(provider_text::tvdb_language(short, &codes)?);
    }
    let asset = assets
        .iter()
        .filter(|a| a.kind == image_kind)
        .min_by_key(|a| match &a.language {
            language if language == &preferred => 0,
            None => 1,
            _ => 2,
        })
        .ok_or(Error::Missing)?;
    let request = match source {
        Tmdb => Request::TmdbImage(format!("/t/p/original{}", asset.id)),
        Tvdb => Request::TvdbImage(asset.id.clone()),
        Fanart => Request::FanartImage(asset.id.clone()),
    };
    let bytes = fetch(request).await.map_err(|_| Error::Unavailable)?;
    let image = artwork::Import {
        kind: image_kind,
        asset: &asset.id,
        bytes: &bytes,
    };
    artwork::ingest_identified(pool, actor, item, source, id, image).await?;
    Ok(())
}
