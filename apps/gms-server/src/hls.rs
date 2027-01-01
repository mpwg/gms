// SPDX-License-Identifier: AGPL-3.0-or-later

//! One current HLS presentation per playback. Only the server knows the
//! account, login and play session. The worker sees an independent job ID.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use crate::{
    ApiResult,
    worker::{Error, Worker},
};
use axum::http::StatusCode;
use gms_store::{progress::Playback, sources::Source};
use gms_types::jobs::{Identity, Job, State, Status, Target, VERSION};
use tokio::{
    sync::{Mutex, OnceCell},
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;

const IDLE: Duration = Duration::from_secs(90);
const MAX_PRESENTATIONS: usize = 1024;

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct Hls {
    root: PathBuf,
    pub(crate) worker: Worker,
    active: Arc<Mutex<HashMap<Uuid, Entry>>>,
}

struct Entry {
    current: Arc<Presentation>,
    touched: Instant,
}

pub(crate) struct Presentation {
    pub play: Playback,
    pub job: Job,
    started: OnceCell<usize>,
}

impl Presentation {
    pub fn segment_count(&self) -> Option<usize> {
        self.started.get().copied()
    }

    pub fn path(&self) -> String {
        format!(
            "/Videos/{}/hls/{}/{}/index.m3u8",
            self.play.item_id, self.play.play_session_id, self.job.id
        )
    }

    fn matches(&self, play: Playback) -> bool {
        self.play.session_id == play.session_id
            && self.play.actor == play.actor
            && self.play.item_id == play.item_id
            && self.play.file_id == play.file_id
    }

    pub fn same_file(&self, file: &Source) -> bool {
        identity(file).as_ref() == Some(&self.job.identity)
    }
}

fn identity(file: &Source) -> Option<Identity> {
    Some(Identity {
        device: file.fs_device.try_into().ok()?,
        inode: file.fs_inode.try_into().ok()?,
        bytes: file.byte_length.try_into().ok()?,
        modified_ns: file.modified_ns,
    })
}

pub(crate) fn unavailable(error: Error) -> StatusCode {
    match error {
        Error::Capacity => StatusCode::TOO_MANY_REQUESTS,
        Error::Conflict | Error::NotFound => StatusCode::NOT_FOUND,
        Error::Invalid => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

impl Hls {
    /// Probe the worker without starting or renewing a job. The deadline
    /// covers connection setup as well as reading the entire response.
    pub(crate) async fn reachable(&self) -> bool {
        matches!(
            timeout(Duration::from_millis(200), self.worker.health()).await,
            Ok(Ok(()))
        )
    }

    pub fn new(root: PathBuf, socket: PathBuf) -> Self {
        Self {
            root,
            worker: Worker::new(socket),
            active: Arc::default(),
        }
    }

    pub(crate) fn plan(&self, file: &Source, video: u64, audio: u64, start_ns: u64) -> Option<Job> {
        let directory = Path::new(&file.root).strip_prefix(&self.root).ok()?;
        let relative = directory.join(&file.relative_path);
        if !relative
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return None;
        }
        let source = relative.to_str()?.to_owned();
        if source.is_empty()
            || source.contains('\\')
            || source.len() > 4096
            || start_ns >= file.duration_ns?.try_into().ok()?
        {
            return None;
        }
        Some(Job {
            version: VERSION,
            id: Uuid::new_v4(),
            source,
            identity: identity(file)?,
            video,
            audio,
            start_ns,
            target: Target::FragmentedMp4,
        })
    }

    // Do not touch the worker or occupy a stream slot on PlaybackInfo.
    pub(crate) async fn register(&self, play: Playback, job: Job, seek: bool) -> ApiResult<String> {
        let mut active = self.active.lock().await;
        active.retain(|_, entry| entry.touched.elapsed() < IDLE);
        let id = play.play_session_id;
        match active.get(&id) {
            Some(old) if !seek || !old.current.matches(play) => return Err(StatusCode::NOT_FOUND),
            None if seek => return Err(StatusCode::NOT_FOUND),
            None if active.len() >= MAX_PRESENTATIONS => return Err(StatusCode::TOO_MANY_REQUESTS),
            _ => (),
        }
        let current = Arc::new(Presentation {
            play,
            job,
            started: OnceCell::new(),
        });
        let path = current.path();
        let old = active.insert(
            id,
            Entry {
                current,
                touched: Instant::now(),
            },
        );
        drop(active);
        if let Some(old) = old {
            self.discard(&old.current).await;
        }
        Ok(path)
    }

    pub(crate) async fn lookup(
        &self,
        play: Uuid,
        job: Uuid,
        user: Uuid,
        session: Uuid,
        item: Uuid,
    ) -> ApiResult<Arc<Presentation>> {
        let active = self.active.lock().await;
        let entry = active.get(&play).ok_or(StatusCode::NOT_FOUND)?;
        let current = &entry.current;
        if entry.touched.elapsed() >= IDLE
            || current.job.id != job
            || current.play.actor != user
            || current.play.session_id != session
            || current.play.item_id != item
        {
            return Err(StatusCode::NOT_FOUND);
        }
        Ok(current.clone())
    }

    // Repeat this check after asynchronous reads. A seek or stop during
    // worker I/O must invalidate even an otherwise successful response.
    pub(crate) async fn touch(&self, presentation: &Presentation) -> bool {
        let mut active = self.active.lock().await;
        if let Some(entry) = active.get_mut(&presentation.play.play_session_id)
            && entry.current.job.id == presentation.job.id
            && entry.touched.elapsed() < IDLE
        {
            entry.touched = Instant::now();
            return true;
        }
        false
    }

    // Called only for a report or ping that PostgreSQL accepted for this login.
    // A worker failure cannot roll back a confirmed playback position.
    pub(crate) async fn heartbeat(&self, actor: Uuid, session: Uuid, play: Uuid) {
        let current = {
            let active = self.active.lock().await;
            let Some(entry) = active.get(&play) else {
                return;
            };
            entry.current.clone()
        };
        if current.play.actor == actor
            && current.play.session_id == session
            && self.touch(&current).await
            && current.segment_count().is_some()
        {
            let _ = timeout(Duration::from_secs(1), self.worker.status(current.job.id)).await;
        }
    }

    async fn discard(&self, presentation: &Presentation) {
        // A missing worker cannot keep a stale URL valid. Its own idle
        // timeout reaps jobs if the cancellation could not be delivered.
        let _ = timeout(
            Duration::from_secs(1),
            self.worker.cancel(presentation.job.id),
        )
        .await;
    }

    /// Only the current generation can establish a remux. The overview
    /// intersects these playback IDs with live database slots.
    pub(crate) async fn active_remuxes(&self) -> HashSet<Uuid> {
        let active = self.active.lock().await;
        let now = Instant::now();
        active
            .iter()
            .filter_map(|(&play, entry)| {
                (entry.current.segment_count().is_some()
                    && now.duration_since(entry.touched) < IDLE)
                    .then_some(play)
            })
            .collect()
    }

    pub(crate) async fn owns(&self, play: Playback) -> bool {
        let active = self.active.lock().await;
        active
            .get(&play.play_session_id)
            .is_some_and(|entry| entry.current.matches(play) && entry.touched.elapsed() < IDLE)
    }

    pub(crate) async fn stop(&self, play: Playback, generation: Option<Uuid>) {
        let mut active = self.active.lock().await;
        let id = play.play_session_id;
        if let Some(entry) = active.get(&id)
            && entry.current.matches(play)
            && generation.is_none_or(|job| job == entry.current.job.id)
        {
            let current = entry.current.clone();
            active.remove(&id);
            drop(active);
            self.discard(&current).await;
        }
    }

    pub(crate) async fn ready(&self, presentation: &Presentation) -> ApiResult<Status> {
        let job = &presentation.job;
        if presentation.started.get().is_none() {
            // Concurrent first reads are idempotent on this exact worker ID.
            self.worker.start(job).await.map_err(unavailable)?;
            if !self.touch(presentation).await {
                self.discard(presentation).await;
                return Err(StatusCode::NOT_FOUND);
            }
        }
        let status = timeout(Duration::from_secs(15), async {
            loop {
                let status = self.worker.status(job.id).await.map_err(unavailable)?;
                match status.state {
                    State::Ready => return Ok(status),
                    State::Indexing => sleep(Duration::from_millis(40)).await,
                    State::Failed => return Err(StatusCode::UNPROCESSABLE_ENTITY),
                    State::Cancelled => return Err(StatusCode::NOT_FOUND),
                }
            }
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
        let count = presentation
            .started
            .get_or_init(|| async { status.durations_ns.len() })
            .await;
        if *count != status.durations_ns.len() {
            return Err(StatusCode::BAD_GATEWAY);
        }
        Ok(status)
    }
}
