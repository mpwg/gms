// SPDX-License-Identifier: AGPL-3.0-or-later

//! Playback notifications and per-edition resume positions.

use std::collections::HashMap;

use axum::{
    Json, Router,
    extract::{FromRequestParts, Query, rejection::JsonRejection},
    http::{StatusCode, request::Parts},
    routing::{get, post},
};
use gms_store::{
    browse,
    progress::{self, Event, Playback},
    startup,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{ApiResult, account_status, sessions};

pub fn routes() -> Router<PgPool> {
    Router::new()
        .route("/UserItems/Resume", get(resume))
        .route("/Sessions/Playing", post(start))
        .route("/Sessions/Playing/Progress", post(update))
        .route("/Sessions/Playing/Stopped", post(stop))
        .route("/Sessions/Playing/Ping", post(ping))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Report {
    #[serde(alias = "itemId")]
    item_id: Uuid,
    #[serde(alias = "mediaSourceId")]
    media_source_id: Uuid,
    #[serde(alias = "playSessionId")]
    play_session_id: Uuid,
    #[serde(alias = "positionTicks")]
    position_ticks: Option<i64>,
    #[serde(alias = "userId")]
    user_id: Option<Uuid>,
    #[serde(alias = "sessionId")]
    session_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Options {
    #[serde(alias = "UserId")]
    user_id: Option<Uuid>,
    #[serde(alias = "PlaySessionId")]
    play_session_id: Option<Uuid>,
    #[serde(alias = "StartIndex", default)]
    start_index: u32,
    #[serde(alias = "Limit")]
    limit: Option<u32>,
    #[serde(alias = "SearchTerm")]
    search_term: Option<String>,
    #[serde(alias = "ParentId")]
    parent_id: Option<Uuid>,
}

struct Viewer {
    pool: PgPool,
    actor: Uuid,
    session_id: Uuid,
    options: Options,
}

impl FromRequestParts<PgPool> for Viewer {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> ApiResult<Self> {
        let session = sessions::current(pool, &parts.headers).await?;
        let Query(options) = Query::<Options>::from_request_parts(parts, pool)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        if options.user_id.is_some_and(|id| id != session.user_id) {
            return Err(StatusCode::FORBIDDEN);
        }
        if options.start_index > i32::MAX as u32
            || options.limit.is_some_and(|n| n > i32::MAX as u32)
            || options
                .search_term
                .as_deref()
                .is_some_and(|term| term.contains('\0'))
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Self {
            pool: pool.clone(),
            actor: session.user_id,
            session_id: session.id,
            options,
        })
    }
}

type Payload = Result<Json<Report>, JsonRejection>;

impl Viewer {
    fn playback(&self, body: Payload) -> ApiResult<(Playback, Option<i64>)> {
        let Json(report) = body.map_err(|_| StatusCode::BAD_REQUEST)?;
        if report.user_id.is_some_and(|id| id != self.actor)
            || report.session_id.is_some_and(|id| id != self.session_id)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        if report.position_ticks.is_some_and(|ticks| ticks < 0) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok((
            Playback {
                actor: self.actor,
                session_id: self.session_id,
                play_session_id: report.play_session_id,
                item_id: report.item_id,
                file_id: report.media_source_id,
            },
            report.position_ticks,
        ))
    }

    async fn report(&self, play: Playback, event: Event) -> ApiResult<StatusCode> {
        accepted(progress::report(&self.pool, play, event).await)
    }
}

fn accepted(result: sqlx::Result<bool>) -> ApiResult<StatusCode> {
    match result {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(StatusCode::FORBIDDEN),
        Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn start(viewer: Viewer, body: Payload) -> ApiResult<StatusCode> {
    let (play, ticks) = viewer.playback(body)?;
    viewer.report(play, Event::Start(ticks)).await
}

async fn update(viewer: Viewer, body: Payload) -> ApiResult<StatusCode> {
    let (play, ticks) = viewer.playback(body)?;
    let position = ticks.ok_or(StatusCode::BAD_REQUEST)?;
    viewer.report(play, Event::Progress(position)).await
}

async fn stop(viewer: Viewer, body: Payload) -> ApiResult<StatusCode> {
    let (play, ticks) = viewer.playback(body)?;
    viewer.report(play, Event::Stop(ticks)).await
}

async fn ping(viewer: Viewer) -> ApiResult<StatusCode> {
    let play = viewer
        .options
        .play_session_id
        .ok_or(StatusCode::BAD_REQUEST)?;
    accepted(progress::ping(&viewer.pool, viewer.actor, viewer.session_id, play).await)
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct ResumePage {
    items: Vec<Value>,
    total_record_count: usize,
    start_index: u32,
}

async fn resume(viewer: Viewer) -> ApiResult<Json<ResumePage>> {
    let positions = progress::resume(&viewer.pool, viewer.actor)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let start_index = viewer.options.start_index;
    if positions.is_empty() {
        return Ok(Json(ResumePage {
            items: Vec::new(),
            total_record_count: 0,
            start_index,
        }));
    }
    let server = startup::settings(&viewer.pool)
        .await
        .map_err(account_status)?
        .id;
    let ids: Vec<_> = positions.iter().map(|position| position.item_id).collect();
    let filter = browse::Filter {
        ids: &ids,
        parent_id: viewer.options.parent_id.filter(|id| *id != server),
        search_term: viewer.options.search_term.as_deref(),
        recursive: true,
        ..browse::Filter::default()
    };
    // Load titles once, then retain confirmation order and one row per cut.
    let entries: HashMap<_, _> = browse::items(&viewer.pool, viewer.actor, &filter)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .items
        .into_iter()
        .map(|entry| (entry.id, crate::browse::item(entry, server)))
        .collect();
    let matches: Vec<_> = positions
        .into_iter()
        .filter_map(|position| entries.get(&position.item_id).map(|item| (position, item)))
        .collect();
    let total_record_count = matches.len();
    let items = matches
        .into_iter()
        .skip(start_index as usize)
        .take(viewer.options.limit.unwrap_or(u32::MAX) as usize)
        .map(|(position, item)| {
            let mut item = item.clone();
            item["UserData"] = json!({
                "Key":position.edition_id.simple().to_string(),
                "ItemId":position.item_id.simple().to_string(),
                "PlaybackPositionTicks":position.position_ticks,
            });
            item["MediaSources"] = json!([{"Id":position.file_id.simple().to_string()}]);
            item
        })
        .collect();
    Ok(Json(ResumePage {
        items,
        total_record_count,
        start_index,
    }))
}
