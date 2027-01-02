// SPDX-License-Identifier: AGPL-3.0-or-later

//! Playback notifications and per-edition resume positions.

use std::collections::HashSet;

use axum::{
    Extension, Json, Router,
    body::HttpBody,
    extract::{FromRequest, FromRequestParts, Query, RawQuery, Request},
    http::{StatusCode, request::Parts},
    response::Result as HttpResult,
    routing::{get, post},
};
use gms_store::{
    progress::{self, Event, PlayerState, StopOutcome},
    resume::VideoKinds,
    slots,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{ApiResult, browse::Catalog, sessions, validation};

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
    play_session_id: Option<Uuid>,
    #[serde(alias = "deviceId")]
    device_id: Option<String>,
    #[serde(alias = "positionTicks")]
    position_ticks: Option<i64>,
    #[serde(alias = "userId")]
    user_id: Option<Uuid>,
    #[serde(alias = "sessionId")]
    session_id: Option<Uuid>,
    #[serde(flatten)]
    player: PlayerState,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Options {
    #[serde(alias = "DeviceId")]
    device_id: Option<String>,
    #[serde(alias = "UserId")]
    user_id: Option<Uuid>,
    #[serde(alias = "PlaySessionId")]
    play_session_id: Option<Uuid>,
}

struct Viewer {
    hls: Option<crate::Hls>,
    pool: PgPool,
    actor: Uuid,
    session_id: Uuid,
    device_id: String,
    options: Options,
}

impl FromRequestParts<PgPool> for Viewer {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> ApiResult<Self> {
        let session = sessions::current(pool, &parts.headers).await?;
        let Query(options) = Query::<Options>::from_request_parts(parts, pool)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        if options.user_id.is_some_and(|id| id != session.user_id)
            || options
                .device_id
                .as_deref()
                .is_some_and(|id| id != session.external_id)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(Self {
            hls: parts.extensions.get::<crate::Hls>().cloned(),
            pool: pool.clone(),
            actor: session.user_id,
            session_id: session.id,
            device_id: session.external_id,
            options,
        })
    }
}

impl Viewer {
    async fn playback(
        &self,
        request: Request,
        field: &str,
    ) -> HttpResult<(slots::Request, Option<i64>, PlayerState)> {
        if request.body().is_end_stream() {
            return Err(validation::missing(field, true).into());
        }
        let Json(report) = Json::<Report>::from_request(request, &())
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        if report.user_id.is_some_and(|id| id != self.actor)
            || report.session_id.is_some_and(|id| id != self.session_id)
            || report.device_id.is_some_and(|id| id != self.device_id)
        {
            return Err(StatusCode::FORBIDDEN.into());
        }
        if report.position_ticks.is_some_and(|ticks| ticks < 0)
            || self
                .options
                .play_session_id
                .is_some_and(|id| Some(id) != report.play_session_id)
        {
            return Err(StatusCode::BAD_REQUEST.into());
        }
        Ok((
            slots::Request {
                actor: self.actor,
                session_id: self.session_id,
                play_session_id: report.play_session_id,
                item_id: report.item_id,
                file_id: report.media_source_id,
            },
            report.position_ticks,
            report.player,
        ))
    }

    async fn report(
        &self,
        play: slots::Request,
        event: Event,
        player: PlayerState,
    ) -> HttpResult<StatusCode> {
        let result = accepted(progress::report_player(&self.pool, play, event, player).await)?;
        if let Some(id) = play.play_session_id {
            self.heartbeat(id).await;
        }
        Ok(result)
    }

    async fn heartbeat(&self, play: Uuid) {
        if let Some(hls) = &self.hls {
            hls.heartbeat(self.actor, self.session_id, play).await;
        }
    }
}

fn accepted(result: sqlx::Result<bool>) -> HttpResult<StatusCode> {
    match result {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(StatusCode::FORBIDDEN.into()),
        Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE.into()),
    }
}

async fn start(viewer: Viewer, request: Request) -> HttpResult<StatusCode> {
    let (play, ticks, player) = viewer.playback(request, "playbackStartInfo").await?;
    viewer.report(play, Event::Start(ticks), player).await
}

async fn update(viewer: Viewer, request: Request) -> HttpResult<StatusCode> {
    let (play, ticks, player) = viewer.playback(request, "playbackProgressInfo").await?;
    let position = ticks.ok_or(StatusCode::BAD_REQUEST)?;
    viewer.report(play, Event::Progress(position), player).await
}

async fn stop(
    viewer: Viewer,
    Extension(sockets): Extension<sessions::Connections>,
    request: Request,
) -> HttpResult<StatusCode> {
    let (play, ticks, player) = viewer.playback(request, "playbackStopInfo").await?;
    let presentation = match (play.playback(), &viewer.hls) {
        (Some(source), Some(hls)) if hls.owns(source).await => Some((source, hls)),
        _ => None,
    };
    match progress::stop_outcome(&viewer.pool, play, ticks, player, presentation.is_some())
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    {
        StopOutcome::Updated => sockets.changed(viewer.actor, play.item_id),
        StopOutcome::Unchanged => (),
        StopOutcome::Rejected => return Err(StatusCode::FORBIDDEN.into()),
    }
    if let Some((source, hls)) = presentation {
        hls.stop(source, None).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn ping(viewer: Viewer) -> HttpResult<StatusCode> {
    let play = viewer
        .options
        .play_session_id
        .ok_or_else(|| validation::missing("playSessionId", false))?;
    let result =
        accepted(progress::ping(&viewer.pool, viewer.actor, viewer.session_id, play).await)?;
    viewer.heartbeat(play).await;
    Ok(result)
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct ResumePage {
    items: Vec<Value>,
    total_record_count: i64,
    start_index: u32,
}

// Jellyfin 12.4.0 OpenAPI, BaseItemKind and MediaType. A valid but
// unsupported inclusion (e.g. Season) differs from an unknown spelling.
pub(crate) const ITEM_KINDS: &[&str] = &[
    "AggregateFolder",
    "Audio",
    "AudioBook",
    "BasePluginFolder",
    "Book",
    "BoxSet",
    "Channel",
    "ChannelFolderItem",
    "CollectionFolder",
    "Episode",
    "Folder",
    "Genre",
    "ManualPlaylistsFolder",
    "Movie",
    "LiveTvChannel",
    "LiveTvProgram",
    "MusicAlbum",
    "MusicArtist",
    "MusicGenre",
    "MusicVideo",
    "Person",
    "Photo",
    "PhotoAlbum",
    "Playlist",
    "PlaylistsFolder",
    "Program",
    "Recording",
    "Season",
    "Series",
    "Studio",
    "Trailer",
    "TvChannel",
    "TvProgram",
    "UserRootFolder",
    "UserView",
    "Video",
    "Year",
];
pub(crate) const MEDIA_TYPES: &[&str] = &["Unknown", "Video", "Audio", "Photo", "Book"];

fn video_kinds(query: &str) -> VideoKinds {
    let mut media = HashSet::new();
    let mut included = HashSet::new();
    let mut excluded = HashSet::new();
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let (choices, selected) = if name.eq_ignore_ascii_case("mediaTypes") {
            (MEDIA_TYPES, &mut media)
        } else if name.eq_ignore_ascii_case("includeItemTypes") {
            (ITEM_KINDS, &mut included)
        } else if name.eq_ignore_ascii_case("excludeItemTypes") {
            (ITEM_KINDS, &mut excluded)
        } else {
            continue;
        };
        for token in value.split(',').map(str::trim) {
            if let Some(&known) = choices.iter().find(|kind| kind.eq_ignore_ascii_case(token)) {
                selected.insert(known);
            }
        }
    }
    if !media.is_empty() && !media.contains("Video") {
        return VideoKinds::Neither;
    }
    let allows = |kind: &str| {
        if included.is_empty() {
            !excluded.contains(kind)
        } else {
            included.contains(kind)
        }
    };
    match (allows("Movie"), allows("Episode")) {
        (true, true) => VideoKinds::Both,
        (true, false) => VideoKinds::Movies,
        (false, true) => VideoKinds::Episodes,
        (false, false) => VideoKinds::Neither,
    }
}

async fn resume(catalog: Catalog, RawQuery(query): RawQuery) -> ApiResult<Json<ResumePage>> {
    let start_index = catalog.options.start_index;
    let filter = gms_store::resume::Filter {
        parent_id: catalog.parent_id(),
        search_term: catalog.options.search_term.as_deref(),
        kinds: video_kinds(query.as_deref().unwrap_or_default()),
        start_index,
        limit: catalog.options.limit,
    };
    let page = gms_store::resume::page(&catalog.pool, catalog.actor, &filter)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let items = page
        .items
        .into_iter()
        .map(|row| {
            let mut item = catalog.present(&row.entry);
            if let Some(duration) = row.data.runtime_ticks {
                item["RunTimeTicks"] = json!(duration);
            }
            item["Container"] = json!(row.container);
            if catalog.include_user_data() {
                item["UserData"] = crate::user_data::dto(row.data);
            }
            item["MediaSources"] = json!([{"Id":row.file_id.simple().to_string()}]);
            item
        })
        .collect();
    Ok(Json(ResumePage {
        items,
        total_record_count: page.total,
        start_index,
    }))
}
