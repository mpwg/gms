// SPDX-License-Identifier: AGPL-3.0-or-later

//! Recent imports for the signed-in viewer. Application keys use inventory instead.

use std::collections::HashSet;

use axum::{Json, extract::RawQuery, response::Result as HttpResult};
use gms_store::browse::{Filter, Page, latest};
use serde_json::{Value, json};

use super::{Catalog, RequestedId, unavailable};
use crate::{progress::ITEM_KINDS, validation};

pub(super) async fn for_user(
    catalog: Catalog,
    requested: RequestedId,
    query: RawQuery,
) -> HttpResult<Json<Vec<Value>>> {
    catalog.require_owner(requested)?;
    get(catalog, query).await
}

pub(super) async fn get(
    catalog: Catalog,
    RawQuery(query): RawQuery,
) -> HttpResult<Json<Vec<Value>>> {
    let mut types = HashSet::new();
    let mut played = None;
    let mut group = None;
    for (name, value) in
        url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
    {
        if name.eq_ignore_ascii_case("includeItemTypes") {
            for token in value.split(',').map(str::trim) {
                if let Some(kind) = ITEM_KINDS.iter().find(|k| k.eq_ignore_ascii_case(token)) {
                    types.insert(kind.to_ascii_lowercase());
                }
            }
            continue;
        }
        let (field, flag) = if name.eq_ignore_ascii_case("isPlayed") {
            ("isPlayed", &mut played)
        } else if name.eq_ignore_ascii_case("groupItems") {
            ("groupItems", &mut group)
        } else {
            continue;
        };
        *flag = Some(value.to_ascii_lowercase().parse::<bool>().map_err(|_| {
            validation::invalid(json!({(field): validation::invalid_value(&value)}))
        })?);
    }

    let kinds: Vec<_> = types.iter().map(String::as_str).collect();
    let filter = Filter {
        parent_id: catalog.parent_id(),
        kinds: &kinds,
        limit: catalog.options.limit,
        ..Filter::default()
    };
    let recent = latest::load(
        &catalog.pool,
        catalog.actor,
        &filter,
        played,
        group.unwrap_or(true),
    )
    .await
    .map_err(unavailable)?;

    // Keep the store's ordering while attaching personal data in one batch.
    let (items, counts): (Vec<_>, Vec<_>) = recent
        .into_iter()
        .map(|row| (row.entry, row.child_count))
        .unzip();
    let Json(mut page) = catalog
        .page(Page {
            items,
            ..Page::default()
        })
        .await?;
    for (item, count) in page.items.iter_mut().zip(counts) {
        if let Some(count) = count {
            item["ChildCount"] = json!(count);
        }
    }
    Ok(Json(page.items))
}
