// SPDX-License-Identifier: AGPL-3.0-or-later

//! An application's inventory never includes user data or filesystem paths.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use axum::{
    Json,
    extract::{Path, Query, Request, State, rejection::PathRejection},
    http::{StatusCode, Uri},
    middleware::Next,
    response::{IntoResponse, Response},
};
use gms_store::{
    api_keys::{self, MasterKey},
    browse::{Library, Page},
    inventory::{self, Order, Title},
    startup,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{ItemPage, ItemTypes, Options, id, unavailable};
use crate::{ApiResult, account_status, admin::no_store, authorization};

fn title(entry: Title, server: Uuid) -> Value {
    let series = entry.kind == "series";
    let mut value = json!({
        "Name":entry.name, "Id":id(entry.id), "ParentId":id(entry.library_id),
        "ServerId":id(server), "Type":if series {"Series"} else {"Movie"},
        "IsFolder":series, "MediaType": if series {"Unknown"} else {"Video"},
        "LocationType":"FileSystem", "ProviderIds":{}
    });
    if let Some(year) = entry.year {
        value["ProductionYear"] = json!(year);
    }
    value["DateCreated"] = json!(entry.created);
    if let (Some(width), Some(height)) = (entry.width, entry.height) {
        value["Width"] = json!(width);
        value["Height"] = json!(height);
        value["IsHD"] = json!(width >= 1280 || height >= 720);
    }
    if let Some(tmdb) = entry.tmdb {
        value["ProviderIds"]["Tmdb"] = json!(tmdb);
    }
    if let Some(tvdb) = entry.tvdb {
        value["ProviderIds"]["Tvdb"] = json!(tvdb);
    }
    value
}

pub(crate) async fn grants(pool: &PgPool, key: i64) -> ApiResult<Vec<Library>> {
    api_keys::catalog_libraries(pool, key)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

pub(crate) async fn latest(
    State(pool): State<PgPool>,
    request: Request,
    next: Next,
) -> ApiResult<Response> {
    let master = request
        .extensions()
        .get::<Arc<MasterKey>>()
        .map(Arc::as_ref);
    let Some(key) = authorization::application_id(&pool, master, request.headers()).await? else {
        return Ok(next.run(request).await);
    };
    let libraries = grants(&pool, key).await?;
    list(&pool, key, &libraries, request.uri(), Order::Latest).await
}

#[derive(Deserialize)]
struct Selection {
    #[serde(alias = "Ids")]
    ids: Option<String>,
    #[serde(alias = "Fields")]
    fields: Option<String>,
}

async fn by_id(pool: &PgPool, key: i64, raw: &str, options: &Options) -> ApiResult<Page<Title>> {
    let ids = raw
        .split(',')
        .map(|s| Uuid::parse_str(s.trim()).map_err(|_| StatusCode::BAD_REQUEST))
        .collect::<ApiResult<Vec<_>>>()?;
    let titles = inventory::details(pool, key, &ids)
        .await
        .map_err(unavailable)?;
    let total = i64::try_from(titles.len()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let items = titles
        .into_iter()
        .skip(options.start_index as usize)
        .take(options.limit.unwrap_or(u32::MAX) as usize)
        .collect();
    Ok(Page { items, total })
}

pub(crate) async fn list(
    pool: &PgPool,
    key: i64,
    libraries: &[Library],
    uri: &Uri,
    order: Order,
) -> ApiResult<Response> {
    let Query(options) =
        Query::<Options>::try_from_uri(uri).map_err(|_| StatusCode::BAD_REQUEST)?;
    // Seerr supplies the owner ID for Latest. Never use it to pick an
    // account, grant access, or add personal state to the result.
    if (order == Order::Name && options.user_id.is_some())
        || options.enable_user_data == Some(true)
        || options.is_favorite.is_some()
        || options.filters.is_some()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let Query(selection) =
        Query::<Selection>::try_from_uri(uri).map_err(|_| StatusCode::BAD_REQUEST)?;
    let start_index = options.start_index;
    let page = if let Some(ids) = selection.ids {
        if order != Order::Name || options.parent_id.is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        by_id(pool, key, &ids, &options).await?
    } else {
        by_library(pool, key, libraries, uri, &options, order).await?
    };
    let server = startup::settings(pool).await.map_err(account_status)?.id;
    let ids: Vec<_> = page.items.iter().map(|t| t.id).collect();
    let mut items: Vec<_> = page
        .items
        .into_iter()
        .map(|item| title(item, server))
        .collect();
    add_sources(pool, key, selection.fields.as_deref(), &ids, &mut items).await?;
    let response = match order {
        Order::Latest => Json(items).into_response(),
        Order::Name => Json(ItemPage {
            items,
            total_record_count: page.total,
            start_index,
        })
        .into_response(),
    };
    Ok(no_store(response).await)
}

// Inventory keys can inspect video profiles. They do not get host paths,
// request headers or playback URLs, even when requesting MediaSources.
async fn add_sources(
    pool: &PgPool,
    key: i64,
    fields: Option<&str>,
    ids: &[Uuid],
    items: &mut [Value],
) -> ApiResult<()> {
    if ids.is_empty()
        || !fields.is_some_and(|s| {
            s.split(',')
                .any(|f| f.trim().eq_ignore_ascii_case("MediaSources"))
        })
    {
        return Ok(());
    }
    struct VideoSource {
        container: Option<String>,
        streams: Vec<Value>,
    }
    let mut sources: HashMap<Uuid, BTreeMap<Uuid, VideoSource>> = HashMap::new();
    for video in inventory::video::sources(pool, key, ids)
        .await
        .map_err(unavailable)?
    {
        let source = sources
            .entry(video.item_id)
            .or_default()
            .entry(video.file_id)
            .or_insert_with(|| VideoSource {
                container: video.container,
                streams: Vec::new(),
            });
        source.streams.push(json!({
            "Type":"Video","Codec":video.codec,"Index":video.index,
            "Width":video.width,"Height":video.height
        }));
    }
    for (item, item_id) in items.iter_mut().zip(ids) {
        if let Some(files) = sources.remove(item_id) {
            item["MediaSources"] = Value::Array(
                files
                    .into_iter()
                    .map(|(file, source)| {
                        json!({
                            "Id":id(file),"Type":"Default","VideoType":"VideoFile",
                            "Container":source.container,"MediaStreams":source.streams
                        })
                    })
                    .collect(),
            );
        }
    }
    Ok(())
}

async fn by_library(
    pool: &PgPool,
    key: i64,
    libraries: &[Library],
    uri: &Uri,
    options: &Options,
    order: Order,
) -> ApiResult<Page<Title>> {
    let library = libraries
        .iter()
        .find(|l| Some(l.id) == options.parent_id)
        .ok_or(StatusCode::FORBIDDEN)?;
    let Query(types) =
        Query::<ItemTypes>::try_from_uri(uri).map_err(|_| StatusCode::BAD_REQUEST)?;
    let wanted = if library.kind == "movies" {
        "Movie"
    } else {
        "Series"
    };
    let start_index = options.start_index;
    let limit = match order {
        Order::Name => options.limit,
        Order::Latest => Some(options.limit.unwrap_or(20)),
    };
    if types
        .include_item_types
        .as_deref()
        .is_none_or(|s| s.split(',').any(|t| t.trim().eq_ignore_ascii_case(wanted)))
    {
        inventory::titles(pool, key, library.id, order, start_index, limit)
            .await
            .map_err(unavailable)
    } else {
        Ok(Page::default())
    }
}

pub(crate) async fn seasons(
    State(pool): State<PgPool>,
    route: Result<Path<Uuid>, PathRejection>,
    request: Request,
    next: Next,
) -> ApiResult<Response> {
    let master = request
        .extensions()
        .get::<Arc<MasterKey>>()
        .map(Arc::as_ref);
    let Some(key) = authorization::application_id(&pool, master, request.headers()).await? else {
        return Ok(next.run(request).await);
    };
    if grants(&pool, key).await?.is_empty() {
        return Err(StatusCode::FORBIDDEN);
    }
    let series = route.map_err(|_| StatusCode::BAD_REQUEST)?.0;
    let options = show_options(request.uri())?;
    let server = startup::settings(&pool).await.map_err(account_status)?.id;
    let items = inventory::shows::seasons(&pool,key,series).await.map_err(unavailable)?
        .into_iter().map(|s| (s.id,json!({
        "Name":s.name,"Id":id(s.id),"ServerId":id(server),"Type":"Season","IsFolder":true,
        "LocationType":"FileSystem","MediaType":"Unknown","IndexNumber":s.number,
        "SeriesId":id(s.series_id),"SeriesName":s.series_name
    }))).collect();
    show_page(&pool, key, &options, items, None).await
}

fn show_options(uri: &Uri) -> ApiResult<Options> {
    let Query(options) =
        Query::<Options>::try_from_uri(uri).map_err(|_| StatusCode::BAD_REQUEST)?;
    if options.enable_user_data == Some(true)
        || options.filters.is_some()
        || options.is_favorite.is_some()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(options)
}

pub(crate) async fn episodes(
    pool: &PgPool,
    key: i64,
    series: Uuid,
    uri: &Uri,
) -> ApiResult<Response> {
    let options = show_options(uri)?;
    let Query(selection) =
        Query::<Selection>::try_from_uri(uri).map_err(|_| StatusCode::BAD_REQUEST)?;
    let server = startup::settings(pool).await.map_err(account_status)?.id;
    let items = inventory::shows::episodes(pool, key, series, options.season_id)
        .await
        .map_err(unavailable)?
        .into_iter()
        .filter(|e| options.season.is_none_or(|s| s == e.season_number))
        .map(|e| {
            let mut item = json!({
                "Name":e.name,"Id":id(e.id),"ServerId":id(server),"Type":"Episode","IsFolder":false,
                "LocationType":"FileSystem","MediaType":"Video","IndexNumber":e.number,
                "SeriesId":id(e.series_id),"SeriesName":e.series_name,
                "SeasonId":id(e.season_id),"SeasonName":e.season_name,
                "ParentIndexNumber":e.season_number,"ProviderIds":{}
            });
            if let Some(tvdb) = e.tvdb {
                item["ProviderIds"]["Tvdb"] = json!(tvdb);
            }
            (e.id, item)
        })
        .collect();
    show_page(pool, key, &options, items, selection.fields.as_deref()).await
}

async fn show_page(
    pool: &PgPool,
    key: i64,
    options: &Options,
    results: Vec<(Uuid, Value)>,
    fields: Option<&str>,
) -> ApiResult<Response> {
    let total_record_count =
        i64::try_from(results.len()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let start_index = options.start_index;
    let (ids, mut items): (Vec<_>, Vec<_>) = results
        .into_iter()
        .skip(start_index as usize)
        .take(options.limit.unwrap_or(u32::MAX) as usize)
        .unzip();
    add_sources(pool, key, fields, &ids, &mut items).await?;
    Ok(no_store(
        Json(ItemPage {
            items,
            total_record_count,
            start_index,
        })
        .into_response(),
    )
    .await)
}
