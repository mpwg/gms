// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bazarr requests a leaf by ID after a successful match, or an entire
//! library on fallback. Only mapped files are eligible in either case.

use std::{collections::HashSet, path::Path};

use axum::{
    extract::{Path as Route, State},
    http::{HeaderMap, StatusCode},
};
use gms_store::{
    managed_lookup::{self, SubtitleSource},
    sources,
};
use sqlx::PgPool;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::{Changes, Channel, Master, Registry, application, lookup_error};
use crate::{ApiResult, playback::verified_open};

pub(super) enum Target {
    MovieOrLibrary(Uuid),
    Series(Uuid),
}

// Reserve all destinations before publishing any part of a request.
fn submit<'a>(jobs: impl IntoIterator<Item = (&'a Channel, Vec<Target>)>) -> ApiResult<()> {
    let mut tickets = Vec::new();
    for (channel, batch) in jobs {
        let ticket = channel
            .subtitle_refresh
            .try_reserve()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        tickets.push((ticket, batch));
    }
    for (ticket, batch) in tickets {
        ticket.send(batch);
    }
    Ok(())
}

/// Bazarr 1.6.3 reports title directories in async mode. Match the exact
/// remote string in the catalog. Never open a path from a request.
pub(super) async fn batch(
    pool: &PgPool,
    grants: Vec<(&Channel, managed_lookup::Scope)>,
    changes: Changes,
) -> ApiResult<StatusCode> {
    if changes.updates.len() > 128 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut paths = Vec::new();
    for change in changes.updates {
        if change.path.is_empty()
            || change.path.len() > 4096
            || change.path.chars().any(char::is_control)
            || change.update_type.as_deref() != Some("Modified")
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        paths.push(change.path);
    }
    paths.sort_unstable();
    paths.dedup();
    let mut claimed = HashSet::new();
    let mut jobs = Vec::new();
    for (channel, scope) in grants {
        let titles =
            managed_lookup::subtitle_targets(pool, channel.operator, channel.instance, &paths)
                .await
                .map_err(lookup_error)?;
        let mut batch = Vec::new();
        for title in titles {
            if !claimed.insert(title.path) {
                return Err(StatusCode::CONFLICT);
            }
            batch.push(match scope.service {
                gms_store::managed::Service::Radarr => Target::MovieOrLibrary(title.item),
                gms_store::managed::Service::Sonarr => Target::Series(title.item),
            });
        }
        if !batch.is_empty() {
            jobs.push((channel, batch));
        }
    }
    if claimed.len() != paths.len() {
        return Err(StatusCode::NOT_FOUND);
    }
    submit(jobs)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn refresh(
    State(pool): State<PgPool>,
    master: Master,
    registry: Registry,
    headers: HeaderMap,
    Route(target): Route<Uuid>,
) -> ApiResult<StatusCode> {
    let (registry, id) = application(&pool, master, registry, &headers).await?;
    let grants = registry.subtitle_grants(&pool, id).await?;
    let mut libraries = Vec::new();
    let mut leaf = None;
    for (channel, scope) in grants {
        let actor = channel.operator;
        let instance = channel.instance;
        if scope.library == target {
            libraries.push((channel, vec![Target::MovieOrLibrary(target)]));
            continue;
        }
        let matches = managed_lookup::subtitle_sources(&pool, actor, instance, target, None)
            .await
            .map_err(lookup_error)?;
        for source in matches {
            if leaf.replace((actor, source)).is_some() {
                return Err(StatusCode::CONFLICT);
            }
        }
    }
    if let Some((actor, source)) = leaf {
        if !libraries.is_empty() {
            return Err(StatusCode::CONFLICT);
        }
        discover(&pool, actor, source).await?;
    } else if libraries.is_empty() {
        return Err(StatusCode::NOT_FOUND);
    } else {
        submit(libraries)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn run(
    pool: PgPool,
    actor: Uuid,
    instance: Uuid,
    mut requests: mpsc::Receiver<Vec<Target>>,
) {
    while let Some(batch) = requests.recv().await {
        for target in batch {
            if reconcile(&pool, actor, instance, target).await.is_err() {
                eprintln!("subtitle refresh incomplete for instance {instance}");
            }
        }
    }
}

async fn reconcile(pool: &PgPool, actor: Uuid, instance: Uuid, target: Target) -> ApiResult<()> {
    let mut after = None;
    let mut failed = false;
    loop {
        let page = match target {
            Target::MovieOrLibrary(id) => {
                managed_lookup::subtitle_sources(pool, actor, instance, id, after).await
            }
            Target::Series(id) => {
                managed_lookup::series_subtitle_sources(pool, actor, instance, id, after).await
            }
        }
        .map_err(lookup_error)?;
        if page.is_empty() {
            break;
        }
        for source in page {
            after = Some(source.file);
            // A missing file must not hide other valid changes.
            failed |= discover(pool, actor, source).await.is_err();
        }
    }
    if failed {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}

async fn discover(pool: &PgPool, actor: Uuid, source: SubtitleSource) -> ApiResult<()> {
    let file = sources::available(pool, actor, source.item, Some(source.file))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .into_iter()
        .next()
        .ok_or(StatusCode::NOT_FOUND)?;
    let tracks = tokio::task::spawn_blocking(move || {
        verified_open(&file).ok_or(StatusCode::NOT_FOUND)?;
        gms_files::subtitles::list(Path::new(&file.root), Path::new(&file.relative_path))
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    // Keep old indices reserved. Reads always verify the current directory
    // and contents so removals and same-name replacements need no cache.
    let names: Vec<_> = tracks.into_iter().map(|track| track.name).collect();
    if !names.is_empty() {
        sources::subtitle_indices(pool, actor, source.item, source.file, &names)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    }
    Ok(())
}
