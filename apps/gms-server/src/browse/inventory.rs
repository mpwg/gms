// SPDX-License-Identifier: AGPL-3.0-or-later

//! An application's inventory never includes user data or filesystem paths.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, Uri},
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
    master: Option<Extension<Arc<MasterKey>>>,
    headers: HeaderMap,
    uri: Uri,
) -> ApiResult<Response> {
    let key = authorization::application_id(&pool, master.as_ref().map(|m| m.0.as_ref()), &headers)
        .await?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let libraries = grants(&pool, key).await?;
    list(&pool, key, &libraries, &uri, Order::Latest).await
}

#[derive(Deserialize)]
struct Selection {
    #[serde(alias = "Ids")]
    ids: Option<String>,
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
    let items: Vec<_> = page
        .items
        .into_iter()
        .map(|item| title(item, server))
        .collect();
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
