// SPDX-License-Identifier: AGPL-3.0-or-later

//! One bounded refresh queue per trusted service. Notification payloads
//! never supply paths, URLs or permissions to the scan.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use axum::{
    Extension, Json, Router,
    extract::{Query, Request, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use gms_store::{api_keys::MasterKey, catalog::ItemKind, managed, managed_lookup};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::mpsc;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{ApiResult, admin, authorization, manager_client, sessions};

mod activity;
mod check;
mod schedule;
mod subtitles;

const INVALID: &str = "GMS_MANAGERS_FILE contains an invalid mapping or unreadable service key";

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Settings {
    instance: Uuid,
    operator: Uuid,
    key_id: i64,
    #[serde(default)]
    subtitle_key_ids: Vec<i64>,
    origin: String,
    api_key_file: PathBuf,
}

struct Job {
    settings: Settings,
    secret: Zeroizing<String>,
    activity: Arc<activity::Activity>,
}

struct Channel {
    instance: Uuid,
    operator: Uuid,
    job: Arc<Job>,
    last_check: Mutex<Option<Check>>,
    subtitle_keys: HashSet<i64>,
    subtitle_refresh: mpsc::Sender<Vec<subtitles::Target>>,
    sender: mpsc::Sender<()>,
}

#[derive(Clone)]
pub struct Managers {
    channels: Arc<HashMap<i64, Channel>>,
    activity: Arc<activity::Activity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    Connected,
    Failed,
}

/// The console receives no endpoint, key ID, credential or remote data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Status {
    pub instance: Uuid,
    pub service: Option<managed::Service>,
    pub last_check: Option<Check>,
}

fn bounded(path: &Path, limit: u64) -> Result<Zeroizing<String>, &'static str> {
    let file = fs::File::open(path).map_err(|_| INVALID)?;
    if !file.metadata().map_err(|_| INVALID)?.is_file() {
        return Err(INVALID);
    }
    let mut buffer = Zeroizing::new(String::new());
    file.take(limit + 1)
        .read_to_string(&mut buffer)
        .map_err(|_| INVALID)?;
    if buffer.len() as u64 > limit {
        return Err(INVALID);
    }
    Ok(buffer)
}

impl Managers {
    /// Libraries in local manager refreshes, once each in UUID order.
    /// Excludes queued requests, scope lookups and remote snapshot fetches.
    pub(crate) fn scanning(&self) -> Vec<Uuid> {
        self.activity.libraries()
    }

    /// Start all jobs only after validating the complete local configuration.
    /// Drop the last handle to stop workers after their current refresh.
    pub fn start(pool: &PgPool, path: &Path) -> Result<Self, &'static str> {
        let settings: Vec<Settings> =
            serde_json::from_str(&bounded(path, 1 << 20)?).map_err(|_| INVALID)?;
        let mut instances = HashSet::new();
        let service_keys: HashSet<_> = settings.iter().map(|s| s.key_id).collect();
        let mut jobs = HashMap::new();
        let activity = Arc::new(activity::Activity::default());
        for entry in settings {
            let mut subtitles = HashSet::new();
            if entry.operator.is_nil()
                || entry.instance.is_nil()
                || entry.key_id <= 0
                || !entry.api_key_file.is_absolute()
                || !instances.insert(entry.instance)
                || jobs.contains_key(&entry.key_id)
                || entry
                    .subtitle_key_ids
                    .iter()
                    .any(|id| *id <= 0 || service_keys.contains(id) || !subtitles.insert(*id))
            {
                return Err(INVALID);
            }
            let secret = bounded(&entry.api_key_file, 4096)?;
            manager_client::validate(&entry.origin, secret.trim_end_matches(['\r', '\n']))
                .map_err(|_| INVALID)?;
            jobs.insert(
                entry.key_id,
                Job {
                    settings: entry,
                    secret,
                    activity: activity.clone(),
                },
            );
        }
        let mut channels = HashMap::new();
        let mut schedule = None;
        for (id, job) in jobs {
            // Probes and imports share the original validated configuration
            // and the same zeroizing allocation for its service key.
            let job = Arc::new(job);
            let (sender, receiver) = mpsc::channel(1);
            let (subtitle_refresh, requests) = mpsc::channel(16);
            if !job.settings.subtitle_key_ids.is_empty() {
                tokio::spawn(subtitles::run(
                    pool.clone(),
                    job.settings.operator,
                    job.settings.instance,
                    requests,
                ));
            }
            channels.insert(
                id,
                Channel {
                    operator: job.settings.operator,
                    instance: job.settings.instance,
                    job: job.clone(),
                    last_check: Mutex::default(),
                    subtitle_keys: job.settings.subtitle_key_ids.iter().copied().collect(),
                    subtitle_refresh,
                    sender,
                },
            );
            let settings = schedule.get_or_insert_with(|| schedule::subscribe(pool.clone()));
            let pool = pool.clone();
            tokio::spawn(schedule::run(settings.clone(), receiver, async move || {
                if job.refresh(&pool).await.is_err() {
                    eprintln!(
                        "manager refresh failed for instance {}",
                        job.settings.instance
                    );
                }
            }));
        }
        Ok(Self {
            channels: Arc::new(channels),
            activity,
        })
    }

    fn channel(&self, id: i64) -> ApiResult<&Channel> {
        self.channels.get(&id).ok_or(StatusCode::FORBIDDEN)
    }

    async fn subtitle_grants(
        &self,
        pool: &PgPool,
        id: i64,
    ) -> ApiResult<Vec<(&Channel, managed_lookup::Scope)>> {
        let mut grants = Vec::new();
        for channel in self
            .channels
            .values()
            .filter(|ch| ch.subtitle_keys.contains(&id))
        {
            match managed_lookup::scope(pool, channel.operator, channel.instance).await {
                Ok(scope) => grants.push((channel, scope)),
                Err(managed::Error::Forbidden | managed::Error::Invalid) => continue,
                Err(error) => return Err(lookup_error(error)),
            }
        }
        if grants.is_empty() {
            return Err(StatusCode::FORBIDDEN);
        }
        grants.sort_unstable_by_key(|(channel, _)| channel.instance);
        Ok(grants)
    }
}

impl Job {
    fn api_key(&self) -> &str {
        self.secret.trim_end_matches(['\r', '\n'])
    }

    async fn refresh(&self, pool: &PgPool) -> Result<(), ()> {
        let config = &self.settings;
        let actor = config.operator;
        let instance = config.instance;
        let scope = managed_lookup::scope(pool, actor, instance)
            .await
            .map_err(|_| ())?;
        if scope.roots.is_empty() {
            return Err(());
        }
        let snapshot = manager_client::fetch(&config.origin, self.api_key(), scope.service)
            .await
            .map_err(|_| ())?;
        self.activity
            .scan(
                scope.library,
                managed::refresh(pool, actor, instance, &scope, snapshot),
            )
            .await
            .map(|_| ())
            .map_err(|_| ())
    }
}

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route(
            "/Library/VirtualFolders",
            get(folders).layer(axum::middleware::map_response(admin::no_store)),
        )
        .route("/Library/Media/Updated", post(update))
        .route("/Library/Refresh", post(refresh))
        .route("/Items/{itemId}/Refresh", post(subtitles::refresh))
}

type Master = Option<Extension<Arc<MasterKey>>>;
type Registry = Option<Extension<Managers>>;

async fn folders(
    State(pool): State<PgPool>,
    master: Master,
    registry: Registry,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<Value>>> {
    let mut allowed = BTreeMap::new();
    if let Some(id) =
        authorization::application_id(&pool, master.as_ref().map(|m| m.0.as_ref()), &headers)
            .await?
    {
        let registry = registry.ok_or(StatusCode::FORBIDDEN)?;
        for (_, scope) in registry.subtitle_grants(&pool, id).await? {
            let kind = match scope.service {
                managed::Service::Radarr => "movies",
                managed::Service::Sonarr => "tvshows",
            };
            allowed.insert(scope.library, (scope.name, kind));
        }
    } else {
        let session = sessions::current(&pool, &headers).await?;
        if session.role != gms_store::accounts::Role::Admin {
            return Err(StatusCode::FORBIDDEN);
        }
        let libraries = gms_store::browse::libraries(&pool, session.user_id)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        for library in libraries {
            let kind = match library.kind.as_str() {
                "movies" => "movies",
                "shows" => "tvshows",
                _ => continue,
            };
            allowed.insert(library.id, (library.name, kind));
        }
    }
    Ok(Json(allowed.into_iter().map(|(id,(name,kind))| {
        json!({"Name":name,"ItemId":id.simple().to_string(),"CollectionType":kind,"Locations":[]})
    }).collect()))
}

async fn application(
    pool: &PgPool,
    master: Master,
    registry: Registry,
    headers: &HeaderMap,
) -> ApiResult<(Managers, i64)> {
    let id = authorization::application_id(pool, master.as_ref().map(|m| m.0.as_ref()), headers)
        .await?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    Ok((registry.ok_or(StatusCode::FORBIDDEN)?.0, id))
}

async fn destination(pool: &PgPool, channel: &Channel) -> ApiResult<mpsc::Sender<()>> {
    managed_lookup::scope(pool, channel.operator, channel.instance)
        .await
        .map_err(lookup_error)?;
    Ok(channel.sender.clone())
}

fn enqueue(sender: mpsc::Sender<()>) -> ApiResult<StatusCode> {
    match sender.try_send(()) {
        Ok(()) | Err(mpsc::error::TrySendError::Full(())) => Ok(StatusCode::NO_CONTENT),
        Err(mpsc::error::TrySendError::Closed(())) => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

#[derive(Deserialize)]
struct Changes {
    #[serde(alias = "Updates")]
    updates: Vec<Change>,
}

#[derive(Deserialize)]
struct Change {
    #[serde(alias = "Path")]
    path: String,
    #[serde(alias = "UpdateType", rename = "updateType")]
    update_type: Option<String>,
}

async fn update(
    State(pool): State<PgPool>,
    master: Master,
    registry: Registry,
    headers: HeaderMap,
    input: Result<Json<Changes>, JsonRejection>,
) -> ApiResult<StatusCode> {
    let (registry, id) = application(&pool, master, registry, &headers).await?;
    let Some(channel) = registry.channels.get(&id) else {
        let grants = registry.subtitle_grants(&pool, id).await?;
        let Json(changes) = input.map_err(|_| StatusCode::BAD_REQUEST)?;
        return subtitles::batch(&pool, grants, changes).await;
    };
    let sender = destination(&pool, channel).await?;
    let Json(changes) = input.map_err(|_| StatusCode::BAD_REQUEST)?;
    if changes.updates.iter().any(|change| {
        change.path.is_empty() || change.update_type.as_ref().is_some_and(String::is_empty)
    }) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if changes.updates.is_empty() {
        return Ok(StatusCode::NO_CONTENT);
    }
    enqueue(sender)
}

async fn refresh(
    State(pool): State<PgPool>,
    master: Master,
    registry: Registry,
    headers: HeaderMap,
) -> ApiResult<StatusCode> {
    let (registry, id) = application(&pool, master, registry, &headers).await?;
    enqueue(destination(&pool, registry.channel(id)?).await?)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Filter {
    #[serde(alias = "ParentId")]
    parent_id: Option<Uuid>,
    #[serde(alias = "IncludeItemTypes")]
    include_item_types: String,
    #[serde(alias = "Years")]
    years: Option<String>,
    #[serde(alias = "Fields")]
    fields: Option<String>,
}

fn lookup_error(error: managed::Error) -> StatusCode {
    match error {
        managed::Error::Forbidden | managed::Error::Invalid => StatusCode::FORBIDDEN,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

/// Keep application keys out of the regular user-scoped catalog extractor.
pub(super) async fn lookup(
    State(pool): State<PgPool>,
    request: Request,
    next: Next,
) -> ApiResult<Response> {
    let master = request
        .extensions()
        .get::<Arc<MasterKey>>()
        .map(Arc::as_ref);
    let Some(id) = authorization::application_id(&pool, master, request.headers()).await? else {
        return Ok(next.run(request).await);
    };
    let libraries = crate::browse::inventory::grants(&pool, id).await?;
    if !libraries.is_empty() {
        return crate::browse::inventory::list(
            &pool,
            id,
            &libraries,
            request.uri(),
            gms_store::inventory::Order::Name,
        )
        .await;
    }
    let registry = request
        .extensions()
        .get::<Managers>()
        .ok_or(StatusCode::FORBIDDEN)?;
    let manager = registry.channels.get(&id);
    let grants = if manager.is_none() {
        registry.subtitle_grants(&pool, id).await?
    } else {
        Vec::new()
    };
    let Query(filter) =
        Query::<Filter>::try_from_uri(request.uri()).map_err(|_| StatusCode::BAD_REQUEST)?;
    let (kind, ty, provider) = match filter.include_item_types.to_ascii_lowercase().as_str() {
        "movie" => (ItemKind::Movie, "Movie", "Tmdb"),
        "series" => (ItemKind::Series, "Series", "Tvdb"),
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    let years: Vec<i32> = filter
        .years
        .as_deref()
        .into_iter()
        .flat_map(|x| x.split(','))
        .map(|s| s.trim().parse().map_err(|_| StatusCode::BAD_REQUEST))
        .collect::<ApiResult<_>>()?;
    let mut hits = Vec::new();
    if let Some(channel) = manager {
        hits = managed_lookup::lookup(&pool, channel.operator, channel.instance, kind, &years)
            .await
            .map_err(lookup_error)?;
    } else {
        let parent = filter.parent_id.ok_or(StatusCode::BAD_REQUEST)?;
        let mut allowed = false;
        for (channel, scope) in grants {
            if scope.library != parent {
                continue;
            }
            allowed = true;
            hits.extend(
                managed_lookup::lookup(&pool, channel.operator, channel.instance, kind, &years)
                    .await
                    .map_err(lookup_error)?,
            );
        }
        if !allowed {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    if manager.is_none() {
        subtitle_candidates(&mut hits);
    }
    let paths = wants(&filter.fields, "Path");
    let providers = wants(&filter.fields, "ProviderIds");
    let mut items = Vec::with_capacity(hits.len());
    for hit in hits {
        let mut value = json!({
            "Id": hit.id.simple().to_string(), "Name": hit.name,
            "Type": ty, "ProductionYear": hit.year
        });
        if paths {
            value["Path"] = Value::String(hit.path);
        }
        if providers {
            value["ProviderIds"] = json!({});
            if let Some(number) = hit.provider {
                value["ProviderIds"][provider] = json!(number.to_string());
            }
        }
        items.push(value);
    }
    Ok(page(items).await)
}

// Bazarr selects from this list, then sends a single ID. Exclude ambiguous
// identities before the client can guess based on instance or list order.
fn subtitle_candidates(hits: &mut Vec<managed_lookup::Hit>) {
    let mut ids = HashMap::new();
    let mut titles = HashMap::new();
    for hit in hits.iter() {
        if let Some(provider) = hit.provider {
            *ids.entry(provider).or_insert(0usize) += 1;
        }
        *titles
            .entry((hit.name.to_lowercase(), hit.year))
            .or_insert(0usize) += 1;
    }
    hits.retain(|hit| match hit.provider {
        Some(provider) => ids[&provider] == 1,
        None => titles[&(hit.name.to_lowercase(), hit.year)] == 1,
    });
    hits.sort_unstable_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
}

fn wants(fields: &Option<String>, wanted: &str) -> bool {
    fields
        .as_deref()
        .is_some_and(|s| s.split(',').any(|f| f.trim().eq_ignore_ascii_case(wanted)))
}

async fn page(items: Vec<Value>) -> Response {
    admin::no_store(
        Json(json!({"Items":items,"TotalRecordCount":items.len(),"StartIndex":0})).into_response(),
    )
    .await
}

#[derive(Deserialize)]
struct EpisodeFilter {
    #[serde(alias = "Season")]
    season: Option<u32>,
    #[serde(alias = "Fields")]
    fields: Option<String>,
}

pub(super) async fn episode_lookup(
    State(pool): State<PgPool>,
    route: Result<axum::extract::Path<Uuid>, axum::extract::rejection::PathRejection>,
    request: Request,
    next: Next,
) -> ApiResult<Response> {
    let master = request
        .extensions()
        .get::<Arc<MasterKey>>()
        .map(Arc::as_ref);
    let Some(id) = authorization::application_id(&pool, master, request.headers()).await? else {
        return Ok(next.run(request).await);
    };
    if !crate::browse::inventory::grants(&pool, id)
        .await?
        .is_empty()
    {
        let series = route.map_err(|_| StatusCode::BAD_REQUEST)?.0;
        return crate::browse::inventory::episodes(&pool, id, series, request.uri()).await;
    }
    let registry = request
        .extensions()
        .get::<Managers>()
        .ok_or(StatusCode::FORBIDDEN)?;
    let series = route.map_err(|_| StatusCode::BAD_REQUEST)?.0;
    let Query(filter) =
        Query::<EpisodeFilter>::try_from_uri(request.uri()).map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut allowed = false;
    let mut episodes = Vec::new();
    for (channel, scope) in registry.subtitle_grants(&pool, id).await? {
        if scope.service != managed::Service::Sonarr {
            continue;
        }
        allowed = true;
        episodes.extend(
            managed_lookup::episodes(&pool, channel.operator, channel.instance, series)
                .await
                .map_err(lookup_error)?,
        );
    }
    if !allowed {
        return Err(StatusCode::FORBIDDEN);
    }
    episodes.sort_by_key(|e| (e.season, e.number, e.id));
    let mut items = Vec::new();
    for entry in episodes {
        if filter
            .season
            .is_some_and(|s| u32::try_from(entry.season) != Ok(s))
        {
            continue;
        }
        let mut row = json!({
            "Id":entry.id.simple().to_string(), "Type":"Episode","Name":entry.name,
            "SeriesId":series.simple().to_string(),
            "ParentIndexNumber":entry.season,"IndexNumber":entry.number
        });
        if wants(&filter.fields, "ProviderIds") {
            row["ProviderIds"] = json!({});
            if let Some(tvdb) = entry.tvdb {
                row["ProviderIds"]["Tvdb"] = json!(tvdb.to_string());
            }
        }
        if wants(&filter.fields, "Path") {
            row["Path"] = Value::String(entry.path);
        }
        items.push(row);
    }
    Ok(page(items).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use managed_lookup::Hit;

    #[test]
    fn ambiguous_bazarr_matches_cannot_be_chosen_by_list_order() {
        let hit = |name: &str, year: i32, provider: Option<i32>| Hit {
            id: Uuid::new_v4(),
            name: name.into(),
            path: format!("/library/{name}"),
            year: Some(year),
            provider,
        };
        let remake = hit("Wave", 2026, None);
        let other = hit("Distinct", 2025, Some(124));
        let input = vec![
            hit("Amber", 2025, Some(123)),
            hit("Other", 2025, Some(123)),
            hit("Wave", 2025, None),
            hit("WAVE", 2025, None),
            remake.clone(),
            other.clone(),
        ];
        for mut rows in [input.clone(), input.into_iter().rev().collect()] {
            subtitle_candidates(&mut rows);
            assert_eq!(rows, [other.clone(), remake.clone()]);
        }
    }
}
