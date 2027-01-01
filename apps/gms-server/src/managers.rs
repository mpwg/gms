// SPDX-License-Identifier: AGPL-3.0-or-later

//! One bounded refresh queue per trusted service. Notification payloads
//! never supply paths, URLs or permissions to the scan.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{
    Extension, Json, Router,
    extract::{Query, Request, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use gms_store::{
    api_keys::{self, MasterKey},
    catalog::ItemKind,
    managed, managed_lookup,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::mpsc;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{ApiResult, admin, authorization, manager_client, sessions};

const INVALID: &str = "GMS_MANAGERS_FILE contains an invalid mapping or unreadable service key";
const REFRESH: Duration = Duration::from_secs(15 * 60);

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
}

struct Channel {
    instance: Uuid,
    operator: Uuid,
    subtitle_keys: HashSet<i64>,
    sender: mpsc::Sender<()>,
}

#[derive(Clone)]
pub struct Managers(Arc<HashMap<i64, Channel>>);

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
    /// Start all jobs only after validating the complete local configuration.
    /// Drop the last handle to stop workers after their current refresh.
    pub fn start(pool: &PgPool, path: &Path) -> Result<Self, &'static str> {
        let settings: Vec<Settings> =
            serde_json::from_str(&bounded(path, 1 << 20)?).map_err(|_| INVALID)?;
        let mut instances = HashSet::new();
        let service_keys: HashSet<_> = settings.iter().map(|s| s.key_id).collect();
        let mut jobs = HashMap::new();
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
                },
            );
        }
        let mut channels = HashMap::new();
        for (id, job) in jobs {
            let (sender, receiver) = mpsc::channel(1);
            channels.insert(
                id,
                Channel {
                    operator: job.settings.operator,
                    instance: job.settings.instance,
                    subtitle_keys: job.settings.subtitle_key_ids.iter().copied().collect(),
                    sender,
                },
            );
            tokio::spawn(job.run(pool.clone(), receiver));
        }
        Ok(Self(Arc::new(channels)))
    }

    fn channel(&self, id: i64) -> ApiResult<&Channel> {
        self.0.get(&id).ok_or(StatusCode::FORBIDDEN)
    }

    fn subtitle_channels(&self, id: i64) -> impl Iterator<Item = &Channel> {
        self.0
            .values()
            .filter(move |ch| ch.subtitle_keys.contains(&id))
    }
}

impl Job {
    async fn run(self, pool: PgPool, mut queue: mpsc::Receiver<()>) {
        loop {
            if self.refresh(&pool).await.is_err() {
                eprintln!(
                    "manager refresh failed for instance {}",
                    self.settings.instance
                );
            }
            // A burst during a scan requests at most one follow-up scan.
            if let Ok(None) = tokio::time::timeout(REFRESH, queue.recv()).await {
                break;
            }
        }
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
        let snapshot = manager_client::fetch(
            &config.origin,
            self.secret.trim_end_matches(['\r', '\n']),
            scope.service,
        )
        .await
        .map_err(|_| ())?;
        managed::refresh(pool, actor, instance, &scope, snapshot)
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
    if let Some(id) = key_id(&pool, master.as_ref().map(|m| m.0.as_ref()), &headers).await? {
        let registry = registry.ok_or(StatusCode::FORBIDDEN)?;
        for channel in registry.subtitle_channels(id) {
            let scope = managed_lookup::scope(&pool, channel.operator, channel.instance)
                .await
                .map_err(lookup_error)?;
            let kind = match scope.service {
                managed::Service::Radarr => "movies",
                managed::Service::Sonarr => "tvshows",
            };
            allowed.insert(scope.library, (scope.name, kind));
        }
        if allowed.is_empty() {
            return Err(StatusCode::FORBIDDEN);
        }
    } else {
        let session = sessions::current(&pool, &headers).await?;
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

async fn key_id(
    pool: &PgPool,
    master: Option<&MasterKey>,
    headers: &HeaderMap,
) -> ApiResult<Option<i64>> {
    let auth = authorization::integration(headers)?;
    let Some(master) = master else {
        return Ok(None);
    };
    let token = auth.token.as_deref().ok_or(StatusCode::UNAUTHORIZED)?;
    api_keys::authenticated_id(pool, master, token)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn destination(
    pool: &PgPool,
    master: Master,
    registry: Registry,
    headers: &HeaderMap,
) -> ApiResult<mpsc::Sender<()>> {
    let id = key_id(pool, master.as_ref().map(|m| m.0.as_ref()), headers)
        .await?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let managers = registry.ok_or(StatusCode::FORBIDDEN)?;
    let channel = managers.channel(id)?;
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
    let sender = destination(&pool, master, registry, &headers).await?;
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
    enqueue(destination(&pool, master, registry, &headers).await?)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Filter {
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
    let Some(id) = key_id(&pool, master, request.headers()).await? else {
        return Ok(next.run(request).await);
    };
    let channel = request
        .extensions()
        .get::<Managers>()
        .ok_or(StatusCode::FORBIDDEN)?
        .channel(id)?;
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
    let fields = |wanted: &str| {
        filter
            .fields
            .as_ref()
            .is_some_and(|s| s.split(',').any(|f| f.trim().eq_ignore_ascii_case(wanted)))
    };
    let hits = managed_lookup::lookup(&pool, channel.operator, channel.instance, kind, &years)
        .await
        .map_err(lookup_error)?;
    let paths = fields("Path");
    let providers = fields("ProviderIds");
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
    Ok(Json(json!({"Items":items,"TotalRecordCount":items.len(),"StartIndex":0})).into_response())
}
