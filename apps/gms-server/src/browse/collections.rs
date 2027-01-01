// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin collections are shared sets. Only administrators can edit them.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{Method, StatusCode, Uri, header},
    response::Result as HttpResult,
    routing::{get, post},
};
use gms_store::{
    accounts::Role,
    collections::{self, Change, Error},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{Catalog, ItemPage, RequestedId, id};
use crate::{ApiResult, admin::Admin, validation};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Collections", post(create))
        .route(
            "/Collections/{collectionId}/Items",
            post(change).delete(change),
        )
        .route("/Items/{itemId}/Collections", get(for_item))
}

pub(super) fn status(error: Error) -> StatusCode {
    match error {
        Error::Forbidden => StatusCode::FORBIDDEN,
        Error::Missing => StatusCode::NOT_FOUND,
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::Database(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[derive(Deserialize)]
struct Create {
    #[serde(alias = "Name")]
    name: String,
    #[serde(default, rename = "isLocked", alias = "IsLocked")]
    locked: bool,
}

// Jellyfin 12.4.0 skips malformed IDs when adding members. GMS validates
// the whole list before creating a collection or removing members.
fn ids(uri: &Uri, reject_invalid: bool) -> ApiResult<Vec<Uuid>> {
    let mut ids = Vec::new();
    for (name, value) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if name.eq_ignore_ascii_case("ids") {
            for value in value.split(',') {
                match Uuid::parse_str(value.trim()) {
                    Ok(id) => ids.push(id),
                    Err(_) if reject_invalid => return Err(StatusCode::BAD_REQUEST),
                    Err(_) => {}
                }
            }
        }
    }
    Ok(ids)
}

async fn create(catalog: Catalog, uri: Uri) -> ApiResult<Json<Value>> {
    if catalog.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    if catalog.parent_id().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let Query(options) =
        Query::<Create>::try_from_uri(&uri).map_err(|_| StatusCode::BAD_REQUEST)?;
    let collection = collections::create(
        &catalog.pool,
        catalog.actor,
        &options.name,
        &ids(&uri, true)?,
        options.locked,
    )
    .await
    .map_err(status)?;
    Ok(Json(json!({"Id":id(collection)})))
}

async fn change(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    requested: RequestedId,
    method: Method,
    uri: Uri,
) -> HttpResult<StatusCode> {
    let Path(requested) = requested.map_err(|_| StatusCode::BAD_REQUEST)?;
    let collection = validation::path_id("collectionId", &requested)?;
    let operation = if method == Method::POST {
        Change::Add
    } else {
        Change::Remove
    };
    let ids = ids(&uri, operation == Change::Remove)?;
    match collections::change(&pool, actor, collection, &ids, operation).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(Error::Missing) if operation == Change::Add => Err((
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain")],
            "Error processing request.",
        )
            .into()),
        Err(error) => Err(status(error).into()),
    }
}

async fn for_item(catalog: Catalog, requested: RequestedId) -> HttpResult<Json<ItemPage>> {
    let Path(requested) = requested.map_err(|_| StatusCode::BAD_REQUEST)?;
    let item = validation::path_id("itemId", &requested)?;
    let start_index = catalog.options.start_index;
    let page = collections::for_item(
        &catalog.pool,
        catalog.actor,
        item,
        start_index,
        catalog.options.limit,
    )
    .await
    .map_err(status)?;
    let items = page.items.into_iter().map(|collection| {
        json!({
            "Id": id(collection.id), "Name": collection.name, "ServerId": id(catalog.server),
            "Type": "BoxSet", "IsFolder": true, "MediaType": "Unknown", "DisplayOrder": "PremiereDate"
        })
    }).collect();
    Ok(Json(ItemPage {
        items,
        total_record_count: page.total,
        start_index,
    }))
}
