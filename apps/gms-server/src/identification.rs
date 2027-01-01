// SPDX-License-Identifier: AGPL-3.0-or-later

//! Private GMS administration for matching scanned files to catalog items.

use axum::{
    Json, Router,
    extract::{Path, Request, State, rejection::PathRejection},
    http::StatusCode,
    middleware::map_response,
    routing::post,
};
use gms_store::identification::{self, Entry, Error, Evidence, Outcome, ReviewReason};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    ApiResult,
    admin::{Admin, no_store, object},
};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Admin/Identification", post(page))
        .route("/Admin/Files/{fileId}/Confirm", post(confirm))
        .route_layer(map_response(no_store))
}

fn status(error: Error) -> StatusCode {
    match error {
        Error::Forbidden => StatusCode::FORBIDDEN,
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::Stale | Error::Conflict => StatusCode::CONFLICT,
        Error::Database => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Cursor {
    after: Option<Uuid>,
    #[serde(default = "default_limit")]
    limit: u32,
}

fn default_limit() -> u32 {
    25
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Selection {
    item_id: Uuid,
}

fn evidence(value: Evidence) -> &'static str {
    match value {
        Evidence::Managed => "Managed",
        Evidence::Manual => "Manual",
        Evidence::ExplicitId => "ExplicitId",
        Evidence::Nfo => "Nfo",
        Evidence::Plex => "Plex",
        Evidence::TitleYear => "TitleYear",
    }
}

fn assigned(file: Uuid, item: Uuid, edition: Uuid, source: Evidence) -> Value {
    json!({
        "FileId":file, "Status":"Assigned", "ItemId":item,
        "EditionId":edition, "Evidence":evidence(source)
    })
}

fn entry(row: Entry) -> ApiResult<Value> {
    let mut result = match row.result {
        Ok(Outcome::Assigned {
            item,
            edition,
            evidence,
        }) => assigned(row.file_id, item, edition, evidence),
        Ok(Outcome::Managed { items }) => json!({
            "FileId":row.file_id, "Status":"Managed", "ItemIds":items
        }),
        Ok(Outcome::Review {
            reason,
            hints,
            incomplete,
            sidecar,
        }) => {
            let reason = match reason {
                ReviewReason::Missing => "Missing",
                ReviewReason::Ambiguous => "Ambiguous",
                ReviewReason::Conflict => "Conflict",
            };
            let hints: Vec<_> = hints
                .into_iter()
                .map(|hint| {
                    json!({
                        "ItemId":hint.candidate, "Evidence":evidence(hint.evidence),
                        "Name":row.names.get(&hint.candidate).map_or("", String::as_str)
                    })
                })
                .collect();
            let mut review = json!({
                "FileId":row.file_id, "Status":"Review",
                "Reason":reason, "Incomplete":incomplete, "Hints":hints
            });
            if let Some(error) = sidecar {
                review["SidecarError"] = json!(error.to_string());
            }
            review
        }
        Err(error @ (Error::Forbidden | Error::Database)) => return Err(status(error)),
        Err(Error::Invalid | Error::Conflict | Error::Stale) => json!({
            "FileId":row.file_id, "Status":"Failed"
        }),
    };
    result["LibraryId"] = json!(row.library_id);
    result["RelativePath"] = json!(row.relative_path);
    Ok(result)
}

async fn page(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let Cursor { after, limit } = object(request).await?;
    let page = identification::page(&pool, actor, after, limit)
        .await
        .map_err(status)?;
    let items = page
        .items
        .into_iter()
        .map(entry)
        .collect::<ApiResult<Vec<_>>>()?;
    Ok(Json(json!({"Items":items, "Next":page.next})))
}

async fn confirm(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    path: Result<Path<Uuid>, PathRejection>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let Path(file) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let Selection { item_id } = object(request).await?;
    let result = identification::confirm(&pool, actor, file, item_id)
        .await
        .map_err(status)?;
    let Outcome::Assigned {
        item,
        edition,
        evidence,
    } = result
    else {
        return Err(StatusCode::CONFLICT);
    };
    Ok(Json(assigned(file, item, edition, evidence)))
}
