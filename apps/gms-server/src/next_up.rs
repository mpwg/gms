// SPDX-License-Identifier: AGPL-3.0-or-later

//! Next episodes for the authenticated viewer.

use axum::{
    Json, Router,
    extract::{Query, rejection::QueryRejection},
    http::StatusCode,
    routing::get,
};
use gms_store::next_up::{self, Filter};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    ApiResult,
    browse::{Catalog, ItemPage},
};

pub fn routes() -> Router<PgPool> {
    Router::new().route("/Shows/NextUp", get(next))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Options {
    #[serde(alias = "SeriesId")]
    series_id: Option<Uuid>,
    #[serde(alias = "EnableResumable")]
    enable_resumable: Option<bool>,
    #[serde(alias = "EnableRewatching")]
    enable_rewatching: Option<bool>,
    #[serde(alias = "EnableTotalRecordCount")]
    enable_total_record_count: Option<bool>,
}

async fn next(
    catalog: Catalog,
    query: Result<Query<Options>, QueryRejection>,
) -> ApiResult<Json<ItemPage>> {
    let Query(options) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let filter = Filter {
        series_id: options.series_id,
        parent_id: catalog.parent_id(),
        start_index: catalog.options.start_index,
        limit: catalog.options.limit,
        include_resumable: options.enable_resumable.unwrap_or(true),
        include_rewatching: options.enable_rewatching.unwrap_or(false),
        count: options.enable_total_record_count.unwrap_or(true),
    };
    let page = next_up::episodes(&catalog.pool, catalog.actor, &filter)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    catalog.page(page).await
}
