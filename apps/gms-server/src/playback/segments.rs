// SPDX-License-Identifier: AGPL-3.0-or-later

//! Chapter ranges such as an intro or credits on the default media source.

use crate::{sessions, validation};
use axum::{
    Json,
    extract::{Path, RawQuery, State, rejection::PathRejection},
    http::{HeaderMap, StatusCode},
    response::Result as HttpResult,
};
use gms_store::media_segments::{self, Kind};
use serde_json::{Value, json};
use sqlx::PgPool;

// Jellyfin 12.4.0 accepts ordinals 0..=5. Use MediaSegmentType schema order.
const KINDS: [(Kind, &str); 6] = [
    (Kind::Unknown, "Unknown"),
    (Kind::Commercial, "Commercial"),
    (Kind::Preview, "Preview"),
    (Kind::Recap, "Recap"),
    (Kind::Outro, "Outro"),
    (Kind::Intro, "Intro"),
];

fn filters(query: &str) -> HttpResult<Vec<Kind>> {
    let mut kinds = Vec::new();
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if !name.eq_ignore_ascii_case("includeSegmentTypes") {
            continue;
        }
        for field in value.split(',').map(str::trim) {
            let ordinal = field.parse::<i32>();
            let kind = if let Ok(index) = ordinal {
                KINDS.get(index as usize)
            } else {
                KINDS
                    .iter()
                    .find(|(_, name)| name.eq_ignore_ascii_case(field))
            };
            let Some(&(kind, _)) = kind else {
                let message = if value.trim().is_empty() || ordinal.is_ok() {
                    json!([format!("The value '{value}' is invalid.")])
                } else {
                    validation::invalid_value(&value)
                };
                return Err(validation::invalid(json!({"includeSegmentTypes":message})).into());
            };
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
    }
    Ok(kinds)
}

pub(super) async fn get(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    requested: Result<Path<String>, PathRejection>,
    RawQuery(query): RawQuery,
) -> HttpResult<Json<Value>> {
    let session = sessions::current(&pool, &headers).await?;
    let Path(raw) = requested.map_err(|_| StatusCode::BAD_REQUEST)?;
    let item = validation::path_id("itemId", &raw)?;
    let kinds = filters(query.as_deref().unwrap_or_default())?;
    let rows = media_segments::list(&pool, session.user_id, item, &kinds)
        .await
        .map_err(super::database)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let items: Vec<_> = rows
        .into_iter()
        .map(|s| {
            json!({
                "Id":s.id.simple().to_string(), "ItemId":item.simple().to_string(),
                "Type":s.kind,"StartTicks":s.start_ticks,"EndTicks":s.end_ticks
            })
        })
        .collect();
    Ok(Json(
        json!({"Items":items,"TotalRecordCount":items.len(),"StartIndex":0}),
    ))
}
