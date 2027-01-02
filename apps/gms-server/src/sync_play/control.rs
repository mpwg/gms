// SPDX-License-Identifier: AGPL-3.0-or-later

//! A queue selection starts a new readiness round. The server owns the
//! playback clock. Receivers start from the same UTC instant.

use super::{
    Client, Group, Update,
    input::{self, Action, Report},
    now,
    queue::{Effect, Queue},
};
use crate::{ApiResult, sessions::Connections};
use axum::{
    body::Bytes,
    extract::{Path, rejection::BytesRejection},
    http::{HeaderMap, StatusCode},
    response::Result as HttpResult,
};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use gms_store::sync_play;
use serde::Serialize;
use serde_json::json;
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Default, Serialize, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    #[default]
    Idle,
    Waiting,
    Playing,
    Paused,
}

#[derive(Default)]
pub(super) struct Playback {
    pub(super) state: State,
    queue: Queue,
    ready: HashSet<Uuid>,
    ignored: HashSet<Uuid>,
    ping: HashMap<Uuid, i64>,
    ticks: i64,
    duration: Option<i64>,
    starts: Option<DateTime<Utc>>,
    pause_when_ready: bool,
}

impl Playback {
    pub(super) fn items(&self) -> Vec<Uuid> {
        self.queue.items()
    }

    pub(super) fn retain(&mut self, members: &[Uuid]) {
        self.ready.retain(|id| members.contains(id));
        self.ignored.retain(|id| members.contains(id));
        self.ping.retain(|id, _| members.contains(id));
    }

    fn bounded(&self, ticks: i64) -> i64 {
        ticks.clamp(0, self.duration.unwrap_or(i64::MAX))
    }

    fn position(&self) -> i64 {
        let elapsed = self.starts.map_or(0, |time| {
            (Utc::now() - time)
                .num_microseconds()
                .unwrap_or_default()
                .max(0)
        });
        self.bounded(self.ticks.saturating_add(elapsed.saturating_mul(10)))
    }

    fn freeze(&mut self, state: State, ticks: i64) {
        self.starts = None;
        self.ticks = self.bounded(ticks);
        self.state = state;
    }

    fn wait(&mut self, ticks: i64) {
        self.freeze(State::Waiting, ticks);
        self.ready.clear();
    }

    fn ready_to_start(&self, members: &[Uuid]) -> bool {
        members
            .iter()
            .all(|member| self.ready.contains(member) || self.ignored.contains(member))
    }
}

async fn permitted(pool: &PgPool, sessions: &[Uuid], queue: &Queue) -> ApiResult<HashSet<Uuid>> {
    let allowed = sync_play::participants(pool, sessions, &queue.items())
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(allowed.into_iter().map(|p| p.id).collect())
}

impl Group {
    pub(super) async fn allow_join(&self, client: &Client) -> ApiResult<()> {
        if !permitted(&client.pool, &[client.actor.id], &self.playback.queue)
            .await?
            .contains(&client.actor.id)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }

    fn notify(&self, sockets: &Connections, to: &[Uuid], mut update: Update) {
        update.items = self.playback.queue.items();
        sockets.sync(to, update);
    }

    fn queue_info(&self, sockets: &Connections, to: &[Uuid], reason: &str) {
        let play = &self.playback;
        let data = play.queue.data(
            reason,
            play.position(),
            play.state == State::Playing,
            &now(),
        );
        self.notify(sockets, to, Update::group(self.id, "PlayQueue", data));
    }

    pub(super) fn welcome(&self, client: &Client) {
        let to = &[client.actor.id];
        if self.playback.queue.current().is_some() {
            self.queue_info(&client.sockets, to, "NewPlaylist");
        } else {
            client.sockets.sync(to, Update::stopped(self.id));
        }
    }

    fn state(&self, sockets: &Connections, reason: &str) {
        self.notify(
            sockets,
            &self.members,
            Update::group(
                self.id,
                "StateUpdate",
                json!({
                    "Reason":reason, "State":self.playback.state,
                }),
            ),
        );
    }

    fn command(&self, sockets: &Connections, to: &[Uuid], name: &str) {
        let play = &self.playback;
        let emitted = Utc::now();
        let when = play
            .starts
            .filter(|time| time > &emitted)
            .unwrap_or(emitted);
        let id = play.queue.current().unwrap_or_default();
        self.notify(
            sockets,
            to,
            Update {
                kind: "SyncPlayCommand",
                items: Vec::new(),
                data: json!({
                    "GroupId":self.id.as_simple(), "PlaylistItemId":id.as_simple(), "Command":name,
                    "PositionTicks":play.position(),
                    "When":when.to_rfc3339_opts(SecondsFormat::Micros,true),
                    "EmittedAt":emitted.to_rfc3339_opts(SecondsFormat::Micros,true),
                }),
            },
        );
    }

    fn begin(&mut self, sockets: &Connections, reason: &str) {
        let play = &mut self.playback;
        let latency = play.ping.values().copied().max().unwrap_or_default();
        let delay = latency.saturating_mul(2).clamp(1000, 5000);
        play.state = State::Playing;
        play.starts = Some(Utc::now() + TimeDelta::milliseconds(delay));
        self.command(sockets, &self.members, "Unpause");
        self.state(sockets, reason);
    }

    fn ready(&mut self, client: &Client, report: Report) {
        let play = &mut self.playback;
        if play.queue.current() != Some(report.id) || play.state != State::Waiting {
            return;
        }
        let id = client.actor.id;
        let sockets = &client.sockets;
        if report.playing || play.bounded(report.ticks).abs_diff(play.ticks) > 5_000_000 {
            self.command(sockets, &[id], "Seek");
            self.state(sockets, "Ready");
            return;
        }
        play.ready.insert(id);
        if !play.ready_to_start(&self.members) {
            self.command(sockets, &[id], "Pause");
        } else if play.pause_when_ready {
            play.state = State::Paused;
            self.command(sockets, &self.members, "Pause");
            self.state(sockets, "Ready");
        } else {
            self.begin(sockets, "Ready");
        }
    }

    pub(super) fn departed(&mut self, sockets: &Connections) {
        if self.playback.state == State::Waiting
            && !self.playback.pause_when_ready
            && (self.members.len() == 1 || self.playback.ready_to_start(&self.members))
        {
            self.begin(sockets, "Unpause");
        }
    }

    fn stop(&mut self, sockets: &Connections) {
        self.command(sockets, &self.members, "Stop");
        self.playback = Playback::default();
    }

    async fn edit(&mut self, client: &Client, action: &Action) -> ApiResult<()> {
        // Check a private candidate. Failed authorization must preserve the
        // live order, playlist IDs, position and every member's readiness.
        let mut candidate = self.playback.queue.clone();
        let effect = candidate.apply(action)?;
        if effect == Effect::Ignored {
            return Ok(());
        }
        if permitted(&client.pool, &self.members, &candidate)
            .await?
            .len()
            != self.members.len()
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let sockets = &client.sockets;
        match effect {
            Effect::Changed(reason) => {
                self.playback.queue = candidate;
                self.queue_info(sockets, &self.members, reason);
            }
            Effect::Selected(reason, ticks) => {
                let item = candidate.current_item().ok_or(StatusCode::BAD_REQUEST)?;
                let duration = sync_play::duration_ticks(&client.pool, client.actor.user_id, item)
                    .await
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                self.playback.queue = candidate;
                self.playback.duration = duration;
                self.playback.pause_when_ready = false;
                self.playback.wait(ticks);
                self.queue_info(sockets, &self.members, reason);
            }
            Effect::Stopped if matches!(action, Action::RemoveFromPlaylist { .. }) => {
                self.playback.queue = candidate;
                self.queue_info(sockets, &self.members, "RemoveItems");
                self.stop(sockets);
            }
            Effect::Stopped => {
                self.playback = Playback {
                    queue: candidate,
                    ..Playback::default()
                };
            }
            Effect::Ignored => (),
        }
        Ok(())
    }

    async fn apply(&mut self, client: &Client, action: Action) -> ApiResult<()> {
        let sockets = &client.sockets;
        let actor = client.actor.id;
        let play = &mut self.playback;
        match action {
            Action::Ping(ms) => {
                play.ping.insert(actor, ms);
            }
            Action::SetIgnoreWait(ignore) => {
                if ignore {
                    play.ignored.insert(actor);
                } else {
                    play.ignored.remove(&actor);
                }
            }
            Action::Ready(report) => self.ready(client, report),
            Action::Buffering(report) => {
                if play.queue.current() == Some(report.id) {
                    if play.state == State::Playing {
                        play.wait(play.position());
                        self.command(sockets, &self.members, "Pause");
                    } else {
                        play.ready.remove(&actor);
                    }
                    self.state(sockets, "Buffer");
                }
            }
            Action::Pause => {
                if play.state != State::Idle {
                    play.pause_when_ready = true;
                    play.freeze(State::Paused, play.position());
                    self.command(sockets, &self.members, "Pause");
                    self.state(sockets, "Pause");
                }
            }
            Action::Unpause => {
                play.pause_when_ready = false;
                match play.state {
                    State::Waiting => self.state(sockets, "Unpause"),
                    State::Paused => self.begin(sockets, "Unpause"),
                    _ => (),
                }
            }
            Action::Seek(ticks) => {
                if play.queue.current().is_some() {
                    play.wait(ticks);
                    self.command(sockets, &self.members, "Seek");
                    self.state(sockets, "Seek");
                }
            }
            Action::Stop => self.stop(sockets),
            other => self.edit(client, &other).await?,
        }
        Ok(())
    }
}

pub(super) async fn handle(
    client: Client,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<StatusCode> {
    let mut meeting = client
        .refresh(|group| group.members.contains(&client.actor.id))
        .await?;
    let group = meeting
        .groups
        .iter_mut()
        .find(|g| g.members.contains(&client.actor.id));
    if group.is_none() && name != "Ping" {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let action = input::parse(&name, &headers, body)?;
    if let Some(group) = group {
        group.apply(&client, action).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}
