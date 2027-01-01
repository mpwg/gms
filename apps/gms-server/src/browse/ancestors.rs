// SPDX-License-Identifier: AGPL-3.0-or-later

//! Resolve the nearest visible parents first, ending at the user's root.

use axum::{Json, extract::Path, http::StatusCode, response::Result as HttpResult};
use gms_store::browse::{self, Filter};
use serde_json::{Value, json};

use super::{Catalog, RequestedId, collection, root, unavailable};
use crate::validation;

pub(super) async fn get(catalog: Catalog, requested: RequestedId) -> HttpResult<Json<Vec<Value>>> {
    let Path(requested) = requested.map_err(|_| StatusCode::BAD_REQUEST)?;
    let requested = validation::path_id("itemId", &requested)?;
    if requested == catalog.server {
        return Ok(Json(Vec::new()));
    }

    let item = browse::detail(&catalog.pool, catalog.actor, requested)
        .await
        .map_err(unavailable)?;
    let mut parents = Vec::new();
    if let Some(entry) = &item {
        let ids: Vec<_> = [entry.season_id, entry.series_id]
            .into_iter()
            .flatten()
            .collect();
        // An empty ID filter would select the entire catalog.
        if !ids.is_empty() {
            let filter = Filter {
                ids: &ids,
                kinds: &["season", "series"],
                ..Filter::default()
            };
            let mut page = browse::items(&catalog.pool, catalog.actor, &filter)
                .await
                .map_err(unavailable)?;
            if page.items.len() != ids.len()
                || page
                    .items
                    .iter()
                    .any(|parent| parent.library_id != entry.library_id)
            {
                return Err(StatusCode::NOT_FOUND.into());
            }
            page.items.sort_by_key(|parent| parent.kind != "season");
            parents = catalog.page(page).await?.0.items;
        }
    }

    // A library is itself addressable. Verify its grant even when there
    // are no season or series rows to read.
    let library_id = item.as_ref().map_or(requested, |entry| entry.library_id);
    let library = catalog
        .libraries()
        .await?
        .into_iter()
        .find(|library| library.id == library_id)
        .ok_or(StatusCode::NOT_FOUND)?;
    if item.is_some() {
        parents.push(collection(library, catalog.server));
    }
    parents.push(root(catalog).await.0);
    for folder in &mut parents {
        folder["MediaType"] = json!("Unknown");
    }
    Ok(Json(parents))
}
