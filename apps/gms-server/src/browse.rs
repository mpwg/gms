// SPDX-License-Identifier: AGPL-3.0-or-later

//! Authenticated library views and catalog queries for movies and shows.

mod ancestors;
mod collections;
mod facets;
pub(super) mod inventory;
mod latest;
mod playlists;
mod selection;
mod suggestions;

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, Query, RawQuery, Request, State, rejection::PathRejection},
    http::{StatusCode, Uri, request::Parts},
    middleware::{Next, from_fn_with_state, map_response},
    response::{IntoResponse, Response, Result as HttpResult},
    routing::get,
};
use gms_store::{
    accounts::Role,
    api_keys::MasterKey,
    browse::{self, Entry, Filter, Library},
    startup, user_data,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{ApiResult, account_status, sessions, validation};

const RESUME: &str = "/UserItems/Resume";
const LATEST: &str = "/Items/Latest";

pub fn routes(pool: &PgPool) -> Router<PgPool> {
    Router::new()
        .route("/UserViews", get(views))
        .route("/Users/{userId}/Views", get(user_views))
        .route("/UserViews/GroupingOptions", get(grouping))
        .route(
            "/Library/MediaFolders",
            get(media_folders).layer(from_fn_with_state(pool.clone(), application_folders)),
        )
        .route("/Items/Root", get(root))
        .route("/Items/Counts", get(counts))
        .route(
            "/Videos/{itemId}/AdditionalParts",
            get(crate::playback::parts::get),
        )
        .merge(facets::routes())
        .merge(collections::routes())
        .route(
            LATEST,
            get(latest::get).layer(from_fn_with_state(pool.clone(), inventory::latest)),
        )
        .route("/Users/{userId}/Items/Latest", get(latest::for_user))
        .route("/Items/Suggestions", get(suggestions::get))
        .route("/Items/{itemId}/Ancestors", get(ancestors::get))
        .route("/Items/{itemId}", get(details))
        .route("/Users/{userId}/Items/{itemId}", get(details))
        .route(
            "/Items",
            get(items).layer(axum::middleware::from_fn_with_state(
                pool.clone(),
                crate::managers::lookup,
            )),
        )
        .route("/Search/Hints", get(hints))
        .route(
            "/Shows/{seriesId}/Seasons",
            get(seasons).layer(from_fn_with_state(pool.clone(), inventory::seasons)),
        )
        .route(
            "/Shows/{seriesId}/Episodes",
            get(episodes).layer(axum::middleware::from_fn_with_state(
                pool.clone(),
                crate::managers::episode_lookup,
            )),
        )
        .route("/Shows/Upcoming", get(upcoming))
        .merge(crate::posters::routes())
        .merge(crate::next_up::routes())
        .route_layer(map_response(catalog_error))
        .merge(playlists::routes())
}

// Jellyfin 12.4.0 returns the same problem details for absent and denied items.
pub(crate) async fn catalog_error(response: Response) -> Response {
    if response.status() == StatusCode::NOT_FOUND {
        return crate::validation::not_found();
    }
    response
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Options {
    #[serde(alias = "UserId")]
    user_id: Option<Uuid>,
    #[serde(alias = "SearchTerm")]
    pub(super) search_term: Option<String>,
    #[serde(alias = "ParentId")]
    parent_id: Option<Uuid>,
    #[serde(alias = "Recursive")]
    recursive: Option<bool>,
    #[serde(alias = "StartIndex", default)]
    pub(super) start_index: u32,
    #[serde(alias = "Limit")]
    pub(super) limit: Option<u32>,
    #[serde(alias = "SeasonId")]
    season_id: Option<Uuid>,
    #[serde(alias = "Season")]
    season: Option<i32>,
    #[serde(alias = "IsHidden")]
    is_hidden: Option<bool>,
    #[serde(alias = "EnableUserData")]
    enable_user_data: Option<bool>,
    #[serde(alias = "EnableImages")]
    enable_images: Option<bool>,
    #[serde(alias = "ImageTypeLimit")]
    image_type_limit: Option<u32>,
    #[serde(alias = "EnableImageTypes")]
    enable_image_types: Option<String>,
    #[serde(alias = "IsFavorite")]
    is_favorite: Option<bool>,
    #[serde(alias = "Filters")]
    filters: Option<String>,
}

#[derive(Deserialize)]
struct ItemTypes {
    #[serde(rename = "includeItemTypes", alias = "IncludeItemTypes")]
    include_item_types: Option<String>,
}

#[derive(Default)]
struct TextFields {
    overview: bool,
    original_title: bool,
    taglines: bool,
    sort_name: bool,
    genres: bool,
}

impl TextFields {
    fn requested(query: &str) -> Self {
        let mut fields = Self::default();
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            if key.eq_ignore_ascii_case("fields") {
                for field in value.split(',').map(str::trim) {
                    fields.overview |= field.eq_ignore_ascii_case("Overview");
                    fields.original_title |= field.eq_ignore_ascii_case("OriginalTitle");
                    fields.taglines |= field.eq_ignore_ascii_case("Taglines");
                    fields.sort_name |= field.eq_ignore_ascii_case("SortName");
                    fields.genres |= field.eq_ignore_ascii_case("Genres");
                }
            }
        }
        fields
    }

    fn insert(&self, entry: &Entry, result: &mut Value) {
        if self.sort_name {
            result["SortName"] = json!(entry.sort_name.as_ref().unwrap_or(&entry.name));
        }
        if self.genres {
            result["Genres"] = json!(entry.genres);
        }
        if self.overview
            && let Some(value) = &entry.overview
        {
            result["Overview"] = json!(value);
        }
        if self.original_title
            && let Some(value) = &entry.original_title
        {
            result["OriginalTitle"] = json!(value);
        }
        if self.taglines
            && let Some(value) = &entry.tagline
        {
            result["Taglines"] = json!([value]);
        }
    }
}

pub(super) struct Catalog {
    pub(super) access: gms_types::bitrate::Access,
    text_fields: TextFields,
    selection: selection::Selection,
    pub(super) pool: PgPool,
    pub(super) actor: Uuid,
    role: Role,
    pub(super) server: Uuid,
    pub(super) options: Options,
    include_item_types: Option<String>,
    include_primary: bool,
    include_backdrop: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct ItemPage {
    items: Vec<Value>,
    total_record_count: i64,
    start_index: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct SearchResult {
    search_hints: Vec<Value>,
    total_record_count: i64,
}

// Only re-read rejected queries. The typed extractor discards the original
// values needed for Jellyfin 12.4.0 validation messages.
fn invalid_query(uri: &Uri) -> Response {
    let mut errors = serde_json::Map::new();
    let query = uri.query().unwrap_or_default();
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let (field, invalid) = match name.as_ref() {
            "startIndex" | "StartIndex" => ("startIndex", value.parse::<i32>().is_err()),
            "limit" | "Limit" => ("limit", value.parse::<i32>().is_err()),
            "imageTypeLimit" | "ImageTypeLimit" => {
                ("imageTypeLimit", value.parse::<i32>().is_err())
            }
            "userId" | "UserId" if uri.path() != RESUME => {
                ("userId", Uuid::parse_str(&value).is_err())
            }
            "parentId" | "ParentId"
                if uri.path().ends_with(LATEST)
                    || matches!(
                        uri.path(),
                        "/Items/Filters" | "/Items/Filters2" | "/Genres" | "/Years"
                    ) =>
            {
                ("parentId", Uuid::parse_str(&value).is_err())
            }
            "recursive" | "Recursive"
                if uri.path() == "/Items/Filters2" || uri.path() == "/Years" =>
            {
                ("recursive", value.parse::<bool>().is_err())
            }
            "isHidden" | "IsHidden" if uri.path() == "/Library/MediaFolders" => {
                ("isHidden", value.parse::<bool>().is_err())
            }
            "isFavorite" | "IsFavorite" if matches!(uri.path(), "/Items/Counts" | "/Genres") => {
                ("isFavorite", value.parse::<bool>().is_err())
            }
            _ => continue,
        };
        if invalid {
            errors.insert(field.to_owned(), validation::invalid_value(&value));
        }
    }
    if errors.is_empty() {
        StatusCode::BAD_REQUEST.into_response()
    } else {
        validation::invalid(Value::Object(errors))
    }
}

// A requested user ID can confirm the current account, never select another.
impl FromRequestParts<PgPool> for Catalog {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> Result<Self, Response> {
        let session = sessions::current(pool, &parts.headers)
            .await
            .map_err(IntoResponse::into_response)?;
        let Query(mut options) =
            Query::<Options>::try_from_uri(&parts.uri).map_err(|_| invalid_query(&parts.uri))?;
        // These endpoints read repeated item types as a list in their own filters.
        let include_item_types = if parts.uri.path().ends_with(LATEST)
            || matches!(
                parts.uri.path(),
                RESUME | "/Genres" | "/Years" | "/Items/Filters" | "/Items/Filters2"
            ) {
            None
        } else {
            let Query(types) = Query::<ItemTypes>::try_from_uri(&parts.uri)
                .map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
            types.include_item_types
        };
        if options.user_id.is_some_and(|id| id != session.user_id) {
            return Err(StatusCode::FORBIDDEN.into_response());
        }
        if options
            .filters
            .as_deref()
            .is_some_and(|filters| filters.split(',').any(|value| value.trim() == "IsFavorite"))
        {
            if options.is_favorite == Some(false) {
                return Err(StatusCode::BAD_REQUEST.into_response());
            }
            options.is_favorite = Some(true);
        }
        if options.start_index > i32::MAX as u32
            || options.limit.is_some_and(|n| n > i32::MAX as u32)
            || options
                .image_type_limit
                .is_some_and(|n| n > i32::MAX as u32)
            || options.season.is_some_and(|n| n < 0)
            || options
                .search_term
                .as_ref()
                .is_some_and(|term| term.contains('\0'))
        {
            return Err(invalid_query(&parts.uri));
        }
        let show_image = |expected: &str| {
            options.enable_images != Some(false)
                && options.image_type_limit != Some(0)
                && options.enable_image_types.as_deref().is_none_or(|types| {
                    types
                        .split(',')
                        .any(|kind| kind.trim().eq_ignore_ascii_case(expected))
                })
        };
        Ok(Self {
            access: crate::access::classify(parts),
            selection: if parts.uri.path() == "/Items" {
                selection::Selection::parse(parts.uri.query().unwrap_or_default()).map_err(
                    |_| {
                        (
                            StatusCode::BAD_REQUEST,
                            [(axum::http::header::CONTENT_TYPE, "text/plain")],
                            "Error processing request.",
                        )
                            .into_response()
                    },
                )?
            } else {
                Default::default()
            },
            text_fields: TextFields::requested(parts.uri.query().unwrap_or_default()),
            pool: pool.clone(),
            actor: session.user_id,
            role: session.role,
            server: startup::settings(pool)
                .await
                .map_err(|error| account_status(error).into_response())?
                .id,
            include_item_types,
            include_primary: show_image("Primary"),
            include_backdrop: show_image("Backdrop"),
            options,
        })
    }
}

fn id(value: Uuid) -> String {
    value.simple().to_string()
}

fn collection(library: Library, server: Uuid) -> Value {
    let kind = if library.kind == "shows" {
        "tvshows"
    } else {
        "movies"
    };
    json!({
        "Name": library.name, "Id": id(library.id), "ServerId": id(server),
        "Type": "CollectionFolder", "CollectionType": kind, "IsFolder": true,
        "ParentId": id(server)
    })
}

fn summary(entry: &Entry) -> Value {
    let mut item = base_item(entry.id, &entry.name, &entry.kind);
    item["IndexNumber"] = json!(entry.index_number);
    item["ParentIndexNumber"] = json!(entry.parent_index_number);
    item
}

pub(crate) fn base_item(item: Uuid, name: &str, kind: &str) -> Value {
    let (kind, folder) = match kind {
        "movie" => ("Movie", false),
        "series" => ("Series", true),
        "season" => ("Season", true),
        "episode" => ("Episode", false),
        _ => ("Video", false),
    };
    json!({
        "Id": id(item), "Name": name, "Type": kind, "IsFolder": folder,
        "MediaType": if folder { "Unknown" } else { "Video" },
    })
}

fn unavailable(_: sqlx::Error) -> StatusCode {
    StatusCode::SERVICE_UNAVAILABLE
}

async fn counts(catalog: Catalog) -> ApiResult<Json<Value>> {
    let counts = browse::counts::load(&catalog.pool, catalog.actor, catalog.options.is_favorite)
        .await
        .map_err(unavailable)?;
    Ok(Json(json!({
        "MovieCount": counts.movies, "SeriesCount": counts.series, "EpisodeCount": counts.episodes,
        "ArtistCount": 0, "ProgramCount": 0, "TrailerCount": 0, "SongCount": 0, "AlbumCount": 0,
        "MusicVideoCount": 0, "BoxSetCount": 0, "BookCount": 0, "ItemCount": counts.total,
    })))
}

async fn root(catalog: Catalog) -> Json<Value> {
    Json(json!({
        "Name":"Root", "Id": id(catalog.server), "ServerId": id(catalog.server),
        "Type":"UserRootFolder", "IsFolder":true
    }))
}

async fn all_folders(catalog: Catalog) -> ApiResult<Json<ItemPage>> {
    let libraries = catalog.libraries().await?;
    folders_page(
        libraries,
        catalog.server,
        catalog.options.start_index,
        catalog.options.limit,
    )
}

async fn views(catalog: Catalog, RawQuery(query): RawQuery) -> HttpResult<Json<ItemPage>> {
    let mut params = url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes());
    let include_hidden = match params.find(|(key, _)| key.eq_ignore_ascii_case("includeHidden")) {
        None => false,
        Some((_, value)) if value.trim().eq_ignore_ascii_case("false") => false,
        Some((_, value)) if value.trim().eq_ignore_ascii_case("true") => true,
        Some((_, value)) => {
            let error = if value.is_empty() {
                json!(["The value '' is invalid."])
            } else {
                validation::invalid_value(&value)
            };
            return Err(validation::invalid(json!({"includeHidden":error})).into());
        }
    };
    let libraries = browse::views(&catalog.pool, catalog.actor, include_hidden)
        .await
        .map_err(unavailable)?;
    Ok(folders_page(libraries, catalog.server, 0, None)?)
}

async fn user_views(
    catalog: Catalog,
    requested: RequestedId,
    query: RawQuery,
) -> HttpResult<Json<ItemPage>> {
    catalog.require_owner(requested)?;
    views(catalog, query).await
}

fn folders_page(
    libraries: Vec<Library>,
    server: Uuid,
    start: u32,
    limit: Option<u32>,
) -> ApiResult<Json<ItemPage>> {
    let total_record_count =
        i64::try_from(libraries.len()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let items: Vec<_> = libraries
        .into_iter()
        .skip(start as usize)
        .take(limit.unwrap_or(u32::MAX) as usize)
        .map(|l| collection(l, server))
        .collect();
    Ok(Json(ItemPage {
        items,
        total_record_count,
        start_index: start,
    }))
}

async fn grouping(catalog: Catalog) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(
        catalog
            .libraries()
            .await?
            .into_iter()
            .map(|library| json!({"Id": id(library.id), "Name": library.name}))
            .collect(),
    ))
}

// A key created by Seerr has no user identity. The grant belongs to the
// key itself, regardless of the account that created it or the app name.
async fn application_folders(
    State(pool): State<PgPool>,
    request: Request,
    next: Next,
) -> ApiResult<Response> {
    let master = request
        .extensions()
        .get::<Arc<MasterKey>>()
        .map(Arc::as_ref);
    let Some(key) = crate::authorization::application_id(&pool, master, request.headers()).await?
    else {
        return Ok(next.run(request).await);
    };
    let mut libraries = inventory::grants(&pool, key).await?;
    if libraries.is_empty() {
        return Err(StatusCode::FORBIDDEN);
    }
    let Query(options) =
        Query::<Options>::try_from_uri(request.uri()).map_err(|_| StatusCode::BAD_REQUEST)?;
    if options.user_id.is_some() {
        return Err(StatusCode::FORBIDDEN);
    }
    if options.is_hidden == Some(true) {
        libraries.clear();
    }
    let server = startup::settings(&pool).await.map_err(account_status)?.id;
    let page = folders_page(libraries, server, options.start_index, options.limit)?;
    Ok(crate::admin::no_store(page.into_response()).await)
}

async fn media_folders(catalog: Catalog) -> ApiResult<Json<ItemPage>> {
    if catalog.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    // GMS currently has no hidden libraries.
    if catalog.options.is_hidden == Some(true) {
        return Ok(Json(ItemPage {
            items: Vec::new(),
            total_record_count: 0,
            start_index: 0,
        }));
    }
    all_folders(catalog).await
}

type RequestedId = Result<Path<String>, PathRejection>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DetailPath {
    user_id: Option<String>,
    item_id: String,
}

async fn details(
    mut catalog: Catalog,
    requested: Result<Path<DetailPath>, PathRejection>,
) -> HttpResult<Json<Value>> {
    let Path(requested) = requested.map_err(|_| StatusCode::BAD_REQUEST)?;
    if let Some(user) = requested.user_id
        && validation::path_id("userId", &user)? != catalog.actor
    {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let requested = validation::path_id("itemId", &requested.item_id)?;
    if requested == catalog.server {
        return Ok(root(catalog).await);
    }
    if let Some(entry) = browse::detail(&catalog.pool, catalog.actor, requested)
        .await
        .map_err(unavailable)?
    {
        catalog.text_fields = TextFields {
            overview: true,
            original_title: true,
            taglines: true,
            sort_name: true,
            genres: true,
        };
        let mut result = catalog.present(&entry);
        if matches!(entry.kind.as_str(), "movie" | "episode") {
            crate::playback::add_item_sources(
                &catalog.pool,
                catalog.actor,
                requested,
                catalog.access,
                &mut result,
            )
            .await?;
        }
        if catalog.include_user_data() {
            let data = user_data::get(&catalog.pool, catalog.actor, requested)
                .await
                .map_err(unavailable)?
                .ok_or(StatusCode::NOT_FOUND)?;
            result["UserData"] = crate::user_data::dto(data);
        }
        return Ok(Json(result));
    }
    if let Some(part) = crate::playback::parts::details(&catalog, requested).await? {
        return Ok(Json(part));
    }
    catalog
        .libraries()
        .await?
        .into_iter()
        .find(|l| l.id == requested)
        .map(|l| Json(collection(l, catalog.server)))
        .ok_or_else(|| StatusCode::NOT_FOUND.into())
}

impl Catalog {
    fn require_owner(&self, requested: RequestedId) -> HttpResult<()> {
        let Path(user_id) = requested.map_err(|_| StatusCode::BAD_REQUEST)?;
        if validation::path_id("userId", &user_id)? != self.actor {
            return Err(StatusCode::FORBIDDEN.into());
        }
        Ok(())
    }

    pub(super) fn parent_id(&self) -> Option<Uuid> {
        self.options
            .parent_id
            .filter(|&parent| parent != self.server)
    }

    pub(super) fn include_user_data(&self) -> bool {
        self.options.enable_user_data != Some(false)
    }

    pub(super) fn present(&self, entry: &Entry) -> Value {
        let mut result = summary(entry);
        result["ServerId"] = json!(id(self.server));
        result["ParentId"] = json!(id(entry.parent_id.unwrap_or(entry.library_id)));
        result["SeriesId"] = json!(entry.series_id.map(id));
        result["SeasonId"] = json!(entry.season_id.map(id));
        result["SeriesName"] = json!(entry.series_name);
        result["SeasonName"] = json!(entry.season_name);
        if let Some(container) = &entry.video_container {
            result["Container"] = json!(container);
            result["VideoType"] = json!("VideoFile");
            if let Some(ticks) = entry.runtime_ticks {
                result["RunTimeTicks"] = json!(ticks);
            }
        }
        self.text_fields.insert(entry, &mut result);
        if let Some(year) = entry.production_year {
            result["ProductionYear"] = json!(year);
        }
        if let Some(date) = &entry.premiere_date {
            result["PremiereDate"] = json!(date);
        }
        if self.include_primary
            && let Some(tag) = entry.primary_tag
        {
            result["ImageTags"] = json!({"Primary":id(tag)});
        }
        if self.include_backdrop
            && let Some(tag) = entry.backdrop_tag
        {
            result["BackdropImageTags"] = json!([id(tag)]);
        }
        result
    }

    async fn libraries(&self) -> ApiResult<Vec<Library>> {
        browse::libraries(&self.pool, self.actor)
            .await
            .map_err(unavailable)
    }

    pub(super) async fn page(&self, page: browse::Page) -> ApiResult<Json<ItemPage>> {
        let mut personal = HashMap::new();
        if self.include_user_data() && !page.items.is_empty() {
            let ids: Vec<_> = page.items.iter().map(|entry| entry.id).collect();
            let data = user_data::for_items(&self.pool, self.actor, &ids)
                .await
                .map_err(unavailable)?;
            personal.extend(data.into_iter().map(|data| (data.item_id, data)));
        }
        let items = page
            .items
            .into_iter()
            .map(|entry| {
                // A playlist can include the same title more than once.
                let data = personal.get(&entry.id).cloned();
                let mut result = self.present(&entry);
                if let Some(data) = data {
                    result["UserData"] = crate::user_data::dto(data);
                }
                result
            })
            .collect();
        Ok(Json(ItemPage {
            items,
            total_record_count: page.total,
            start_index: self.options.start_index,
        }))
    }

    async fn search(&self, recursive: bool) -> ApiResult<browse::Page> {
        let options = &self.options;
        let mut kinds = Vec::new();
        if let Some(types) = &self.include_item_types {
            for kind in types.split(',') {
                kinds.push(match kind.trim() {
                    "Movie" => "movie",
                    "Series" => "series",
                    "Season" => "season",
                    "Episode" => "episode",
                    _ => return Err(StatusCode::BAD_REQUEST),
                });
            }
        }
        let genres_by_id = facets::selected_genres(self, &self.selection.genre_ids).await?;
        let filter = Filter {
            parent_id: self.parent_id(),
            genres_by_id: genres_by_id.as_deref(),
            is_favorite: options.is_favorite,
            search_term: options.search_term.as_deref(),
            genres: &self.selection.genres,
            years: &self.selection.years,
            sort_name: self.selection.sort_name.or_else(|| {
                matches!(kinds.as_slice(), ["movie"] | ["series"])
                    .then_some(browse::SortDirection::Ascending)
            }),
            kinds: &kinds,
            recursive,
            start_index: options.start_index,
            limit: options.limit,
            ..Filter::default()
        };
        browse::items(&self.pool, self.actor, &filter)
            .await
            .map_err(unavailable)
    }
}

async fn items(catalog: Catalog) -> ApiResult<Json<ItemPage>> {
    let recursive = catalog.options.recursive.unwrap_or_default();
    if catalog.options.parent_id == Some(catalog.server)
        && !recursive
        && catalog.options.search_term.is_none()
        && catalog.include_item_types.is_none()
        && catalog.options.is_favorite.is_none()
        && catalog.selection.genres.is_empty()
        && catalog.selection.genre_ids.is_empty()
        && catalog.selection.years.is_empty()
    {
        return all_folders(catalog).await;
    }
    catalog.page(catalog.search(recursive).await?).await
}

async fn upcoming(catalog: Catalog) -> ApiResult<Json<ItemPage>> {
    let filter = Filter {
        upcoming: true,
        recursive: true,
        parent_id: catalog.parent_id(),
        start_index: catalog.options.start_index,
        limit: catalog.options.limit,
        ..Filter::default()
    };
    let page = browse::items(&catalog.pool, catalog.actor, &filter)
        .await
        .map_err(unavailable)?;
    catalog.page(page).await
}

async fn seasons(catalog: Catalog, series: RequestedId) -> HttpResult<Json<ItemPage>> {
    show_items(catalog, series, "season").await
}

async fn episodes(catalog: Catalog, series: RequestedId) -> HttpResult<Json<ItemPage>> {
    show_items(catalog, series, "episode").await
}

async fn show_items(
    catalog: Catalog,
    series: RequestedId,
    kind: &str,
) -> HttpResult<Json<ItemPage>> {
    let Path(series) = series.map_err(|_| StatusCode::BAD_REQUEST)?;
    let series = validation::path_id("seriesId", &series)?;
    browse::detail(&catalog.pool, catalog.actor, series)
        .await
        .map_err(unavailable)?
        .filter(|entry| entry.kind == "series")
        .ok_or(StatusCode::NOT_FOUND)?;
    let mut filter = Filter {
        series_id: Some(series),
        kinds: &[kind],
        ..Filter::default()
    };
    if kind == "episode" {
        filter.season_id = catalog.options.season_id;
        filter.season = catalog.options.season;
        filter.start_index = catalog.options.start_index;
        filter.limit = catalog.options.limit;
    }
    let page = browse::items(&catalog.pool, catalog.actor, &filter)
        .await
        .map_err(unavailable)?;
    Ok(catalog.page(page).await?)
}

async fn hints(catalog: Catalog) -> HttpResult<Json<SearchResult>> {
    let term = catalog
        .options
        .search_term
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| validation::missing("searchTerm", false))?;
    let page = catalog.search(true).await?;
    let search_hints = page
        .items
        .into_iter()
        .map(|entry| {
            let mut hint = summary(&entry);
            hint["MatchedTerm"] = json!(term);
            hint["Series"] = json!(entry.series_name);
            if catalog.include_primary
                && let Some(tag) = entry.primary_tag
            {
                hint["PrimaryImageTag"] = json!(id(tag));
            }
            if catalog.include_backdrop
                && let Some(tag) = entry.backdrop_tag
            {
                hint["BackdropImageItemId"] = json!(id(entry.id));
                hint["BackdropImageTag"] = json!(id(tag));
            }
            hint
        })
        .collect();
    Ok(Json(SearchResult {
        search_hints,
        total_record_count: page.total,
    }))
}
