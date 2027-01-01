// SPDX-License-Identifier: AGPL-3.0-or-later

//! Suggestions use the current account's visible catalog in catalog order.

use std::collections::HashSet;

use axum::{Json, extract::RawQuery, http::StatusCode, response::Result as HttpResult};
use gms_store::browse::{self, Filter};
use serde_json::json;

use super::{Catalog, ItemPage, unavailable};
use crate::{
    progress::{ITEM_KINDS, MEDIA_TYPES},
    validation,
};

pub(super) async fn get(catalog: Catalog, RawQuery(query): RawQuery) -> HttpResult<Json<ItemPage>> {
    let mut types = HashSet::new();
    let mut media = HashSet::new();
    let mut count_all = false;
    for (name, value) in
        url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
    {
        let (choices, selected) = if name.eq_ignore_ascii_case("type") {
            (ITEM_KINDS, &mut types)
        } else if name.eq_ignore_ascii_case("mediaType") {
            (MEDIA_TYPES, &mut media)
        } else if name.eq_ignore_ascii_case("enableTotalRecordCount") {
            count_all = value.eq_ignore_ascii_case("true");
            if !count_all && !value.eq_ignore_ascii_case("false") {
                return Err(validation::invalid(json!({
                    "enableTotalRecordCount": validation::invalid_value(&value)
                }))
                .into());
            }
            continue;
        } else {
            continue;
        };
        // Unknown spellings are ignored. Known types outside the GMS catalog
        // still constrain the selection, e.g. Audio alone matches nothing.
        for token in value.split(',').map(str::trim) {
            if let Some(&known) = choices.iter().find(|v| v.eq_ignore_ascii_case(token)) {
                selected.insert(known);
            }
        }
    }

    let kinds: Vec<_> = [
        ("Movie", "Video", "movie"),
        ("Episode", "Video", "episode"),
        ("Series", "Unknown", "series"),
        ("Season", "Unknown", "season"),
    ]
    .into_iter()
    .filter(|(kind, format, _)| {
        (types.is_empty() || types.contains(kind)) && (media.is_empty() || media.contains(format))
    })
    .map(|(_, _, kind)| kind)
    .collect();
    // An empty filter in the store would include every kind.
    if kinds.is_empty() {
        return Ok(catalog.page(browse::Page::default()).await?);
    }
    let filter = Filter {
        kinds: &kinds,
        start_index: catalog.options.start_index,
        limit: catalog.options.limit,
        ..Filter::default()
    };
    let mut page = browse::items(&catalog.pool, catalog.actor, &filter)
        .await
        .map_err(unavailable)?;
    if !count_all {
        page.total =
            i64::try_from(page.items.len()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    Ok(catalog.page(page).await?)
}
