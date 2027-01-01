// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bounded, on-demand jobs for the local media worker.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use axum::http::StatusCode;
use gms_media::remux::Remux;
use gms_types::jobs::{Identity, Job, MAX_SEGMENTS, State, Status, VERSION};
use tokio::{
    sync::{Mutex, MutexGuard, Notify, OwnedSemaphorePermit, Semaphore},
    task::spawn_blocking,
};
use uuid::Uuid;

const IDLE: Duration = Duration::from_secs(90);
const RETENTION: Duration = Duration::from_secs(20);
const MAX_ENTRIES: usize = 64;
const MAX_ACTIVE: usize = 8;
const MAX_READS: usize = 16;

#[derive(Clone)]
pub struct Engine {
    root: Arc<Path>,
    jobs: Arc<Mutex<HashMap<Uuid, Entry>>>,
    slots: Arc<Semaphore>,
    reads: Arc<Semaphore>,
}

struct Task {
    job: Job,
    stopped: AtomicBool,
    wake: Notify,
}

struct Entry {
    task: Arc<Task>,
    touched: Instant,
    phase: Phase,
}

enum Phase {
    Indexing,
    Ready(Ready),
    Failed,
    Cancelled,
}

struct Ready {
    media: Arc<Mutex<Media>>,
    delivered: HashSet<u32>,
    first_ns: u64,
    durations_ns: Vec<u64>,
}

struct Media {
    file: Arc<File>,
    remux: Remux<Input>,
    // Keep the slot even if the request disappears while blocking I/O runs.
    _slot: OwnedSemaphorePermit,
}

struct Input {
    file: Arc<File>,
    task: Arc<Task>,
}

impl Entry {
    fn status(&self) -> Status {
        let (state, completed, first_ns, durations_ns) = match &self.phase {
            Phase::Indexing => (State::Indexing, 0, 0, Vec::new()),
            Phase::Failed => (State::Failed, 0, 0, Vec::new()),
            Phase::Cancelled => (State::Cancelled, 0, 0, Vec::new()),
            Phase::Ready(ready) => (
                State::Ready,
                ready.delivered.len() as u32,
                ready.first_ns,
                ready.durations_ns.clone(),
            ),
        };
        Status {
            version: VERSION,
            id: self.task.job.id,
            state,
            completed,
            first_ns,
            durations_ns,
        }
    }

    fn active(&self) -> bool {
        matches!(self.phase, Phase::Indexing | Phase::Ready(_))
    }

    fn touch(&mut self) {
        if self.active() {
            self.touched = Instant::now();
        }
    }

    fn stop(&mut self, phase: Phase, now: Instant) {
        if self.active() {
            self.task.stopped.store(true, Ordering::Relaxed);
            self.task.wake.notify_waiters();
            self.phase = phase;
            self.touched = now;
        }
    }
}

fn expire(jobs: &mut HashMap<Uuid, Entry>, now: Instant) {
    jobs.retain(|_, entry| {
        let age = now.saturating_duration_since(entry.touched);
        if !entry.active() {
            return age < RETENTION;
        }
        if age >= IDLE {
            entry.stop(Phase::Cancelled, now);
        }
        true
    });
}

fn validate(job: &Job) -> Result<(), StatusCode> {
    if job.version != VERSION {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    // Path::components normalizes internal "." and empty components away.
    if job.id.is_nil()
        || job.source.len() > 4096
        || job.source.contains(['\0', '\\'])
        || job
            .source
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
        || job.video == job.audio
        || !(1..1 << 56).contains(&job.video)
        || !(1..1 << 56).contains(&job.audio)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

impl Engine {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root: root.into(),
            jobs: Arc::default(),
            slots: Arc::new(Semaphore::new(MAX_ACTIVE)),
            reads: Arc::new(Semaphore::new(MAX_READS)),
        }
    }

    // Nothing may renew or publish a job between its deadline and the next
    // periodic sweep. Check expiry under the same lock as the operation.
    async fn current_jobs(&self) -> MutexGuard<'_, HashMap<Uuid, Entry>> {
        let mut jobs = self.jobs.lock().await;
        expire(&mut jobs, Instant::now());
        jobs
    }

    pub async fn start(&self, job: Job) -> Result<(bool, Status), StatusCode> {
        validate(&job)?;
        let mut jobs = self.current_jobs().await;
        if let Some(entry) = jobs.get_mut(&job.id) {
            if entry.task.job != job {
                return Err(StatusCode::CONFLICT);
            }
            entry.touch();
            return Ok((false, entry.status()));
        }
        if jobs.len() >= MAX_ENTRIES {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let task = Arc::new(Task {
            job,
            stopped: AtomicBool::new(false),
            wake: Notify::new(),
        });
        let entry = Entry {
            task: task.clone(),
            touched: Instant::now(),
            phase: Phase::Indexing,
        };
        let status = entry.status();
        jobs.insert(status.id, entry);
        drop(jobs);
        let engine = self.clone();
        tokio::spawn(async move {
            let root = engine.root.clone();
            let worker = task.clone();
            let result = spawn_blocking(move || Ready::open(&root, worker, slot)).await;
            let mut jobs = engine.current_jobs().await;
            // A cancelled worker may finish after the UUID has been reused.
            if let Some(entry) = jobs.get_mut(&task.job.id)
                && Arc::ptr_eq(&entry.task, &task)
                && matches!(entry.phase, Phase::Indexing)
            {
                match result {
                    Ok(Ok(ready)) => entry.phase = Phase::Ready(ready),
                    _ => entry.stop(Phase::Failed, Instant::now()),
                }
            }
        });
        Ok((true, status))
    }

    pub async fn status(&self, id: Uuid) -> Result<Status, StatusCode> {
        let mut jobs = self.current_jobs().await;
        let entry = jobs.get_mut(&id).ok_or(StatusCode::NOT_FOUND)?;
        entry.touch();
        Ok(entry.status())
    }

    pub async fn cancel(&self, id: Uuid) -> Result<Status, StatusCode> {
        let mut jobs = self.current_jobs().await;
        let entry = jobs.get_mut(&id).ok_or(StatusCode::NOT_FOUND)?;
        entry.stop(Phase::Cancelled, Instant::now());
        Ok(entry.status())
    }

    pub async fn init(&self, id: Uuid) -> Result<Vec<u8>, StatusCode> {
        self.read(id, None).await
    }

    pub async fn fragment(&self, id: Uuid, index: u32) -> Result<Vec<u8>, StatusCode> {
        self.read(id, Some(index)).await
    }

    async fn read(&self, id: Uuid, index: Option<u32>) -> Result<Vec<u8>, StatusCode> {
        let (task, media) = {
            let mut jobs = self.current_jobs().await;
            let entry = jobs.get_mut(&id).ok_or(StatusCode::NOT_FOUND)?;
            let Phase::Ready(ready) = &entry.phase else {
                return Err(StatusCode::CONFLICT);
            };
            if index.is_some_and(|i| i as usize >= ready.durations_ns.len()) {
                return Err(StatusCode::NOT_FOUND);
            }
            entry.touched = Instant::now();
            (entry.task.clone(), ready.media.clone())
        };
        // Bound both the blocking work and requests waiting for one file cursor.
        let permit = self
            .reads
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let worker = task.clone();
        let root = self.root.clone();
        let read = async move {
            let mut media = media.lock_owned().await;
            spawn_blocking(move || {
                let _permit = permit;
                media.read(&root, &worker, index)
            })
            .await
        };
        // Register before checking the flag so a stop cannot be missed.
        // A running blocking task keeps its permits and checks the same flag.
        let stopped = task.wake.notified();
        task.check().map_err(|_| StatusCode::CONFLICT)?;
        let result = tokio::select! {
            _ = stopped => return Err(StatusCode::CONFLICT),
            result = read => result,
        };
        let mut jobs = self.current_jobs().await;
        let entry = jobs
            .get_mut(&id)
            .filter(|e| Arc::ptr_eq(&e.task, &task))
            .ok_or(StatusCode::NOT_FOUND)?;
        let Phase::Ready(ready) = &mut entry.phase else {
            return Err(StatusCode::CONFLICT);
        };
        let Ok(Ok(bytes)) = result else {
            entry.stop(Phase::Failed, Instant::now());
            return Err(StatusCode::CONFLICT);
        };
        if let Some(index) = index {
            ready.delivered.insert(index);
        }
        entry.touched = Instant::now();
        Ok(bytes)
    }

    pub async fn reap(&self) {
        self.reap_at(Instant::now()).await
    }

    async fn reap_at(&self, now: Instant) {
        expire(&mut *self.jobs.lock().await, now);
    }
}

fn verify(file: &File, expected: &Identity) -> io::Result<()> {
    let meta = file.metadata()?;
    let modified = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    if meta.dev() != expected.device
        || meta.ino() != expected.inode
        || meta.len() != expected.bytes
        || i64::try_from(modified.as_nanos()).ok() != Some(expected.modified_ns)
    {
        return Err(io::Error::other("source changed"));
    }
    Ok(())
}

impl Task {
    fn check(&self) -> io::Result<()> {
        if self.stopped.load(Ordering::Relaxed) {
            // read_exact retries Interrupted, so cancellation needs a terminal error.
            return Err(io::Error::other("job stopped"));
        }
        Ok(())
    }

    fn open(&self, root: &Path) -> io::Result<File> {
        self.check()?;
        let file = gms_files::open(root, Path::new(&self.job.source))?;
        verify(&file, &self.job.identity)?;
        Ok(file)
    }

    // Check both the pinned descriptor and the current name at operation
    // boundaries. A rename can leave a valid but inaccessible old descriptor.
    fn finish(&self, root: &Path, file: &File) -> io::Result<()> {
        verify(file, &self.job.identity)?;
        self.open(root)?;
        self.check()
    }
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.task.check()?;
        let limit = buf.len().min(64 * 1024);
        (&*self.file).read(&mut buf[..limit])
    }
}

impl Seek for Input {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.task.check()?;
        (&*self.file).seek(pos)
    }
}

impl Ready {
    fn open(root: &Path, task: Arc<Task>, slot: OwnedSemaphorePermit) -> io::Result<Self> {
        let file = Arc::new(task.open(root)?);
        let input = Input {
            file: file.clone(),
            task: task.clone(),
        };
        let job = &task.job;
        let remux = Remux::open(input, job.video, job.audio, job.start_ns)?;
        task.finish(root, &file)?;
        let segments = remux.segments();
        if !(1..=MAX_SEGMENTS).contains(&segments.len()) {
            return Err(io::Error::other("invalid segment count"));
        }
        let first_ns = segments[0].start_ns;
        let durations_ns = segments.iter().map(|s| s.duration_ns).collect();
        let media = Media {
            file,
            remux,
            _slot: slot,
        };
        Ok(Self {
            media: Arc::new(Mutex::new(media)),
            delivered: HashSet::new(),
            first_ns,
            durations_ns,
        })
    }
}

impl Media {
    fn read(&mut self, root: &Path, task: &Task, index: Option<u32>) -> io::Result<Vec<u8>> {
        task.check()?;
        verify(&self.file, &task.job.identity)?;
        let bytes = match index {
            None => self.remux.init().to_vec(),
            Some(i) => self.remux.fragment(i as usize)?,
        };
        task.finish(root, &self.file)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gms_types::jobs::{Identity, Target};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
        path::Path,
        time::{Duration, Instant, UNIX_EPOCH},
    };
    use tokio::sync::Barrier;

    fn job() -> Job {
        Job {
            version: VERSION,
            id: Uuid::new_v4(),
            source: "sample.mkv".into(),
            identity: Identity {
                device: 1,
                inode: 2,
                bytes: 64,
                modified_ns: 3,
            },
            video: 1,
            audio: 2,
            start_ns: 0,
            target: Target::FragmentedMp4,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_identical_starts_register_exactly_one_job() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let job = job();
        let barrier = Arc::new(Barrier::new(2));
        let start = || {
            let engine = engine.clone();
            let job = job.clone();
            let barrier = barrier.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                engine.start(job).await.unwrap()
            })
        };
        let (a, b) = tokio::join!(start(), start());
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_ne!(a.0, b.0);
        assert_eq!((a.1.id, b.1.id), (job.id, job.id));
        assert_eq!(engine.status(job.id).await.unwrap().id, job.id);
        let mut other = job.clone();
        other.start_ns = 1_000_000_000;
        assert_eq!(engine.start(other).await, Err(StatusCode::CONFLICT));
    }

    #[tokio::test]
    async fn invalid_contract_or_path_does_not_reserve_an_id() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let mut bad = job();
        bad.version = VERSION + 1;
        assert_eq!(
            engine.start(bad.clone()).await,
            Err(StatusCode::UNPROCESSABLE_ENTITY)
        );
        bad.version = VERSION;
        for path in [
            "",
            "/tmp/file.mkv",
            "../file",
            "dir/../file",
            "dir//file",
            "./file",
            "file/",
            "a\0b",
            "a\\b",
        ] {
            bad.source = path.into();
            assert_eq!(
                engine.start(bad.clone()).await,
                Err(StatusCode::BAD_REQUEST)
            );
        }
        bad.source = "file.mkv".into();
        bad.audio = bad.video;
        assert_eq!(
            engine.start(bad.clone()).await,
            Err(StatusCode::BAD_REQUEST)
        );
        bad.audio = 0;
        assert_eq!(
            engine.start(bad.clone()).await,
            Err(StatusCode::BAD_REQUEST)
        );
        assert_eq!(engine.status(bad.id).await, Err(StatusCode::NOT_FOUND));
        assert_eq!(engine.cancel(bad.id).await, Err(StatusCode::NOT_FOUND));
    }

    #[tokio::test]
    async fn cancellation_is_terminal_even_if_the_indexer_finishes_later() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let job = job();
        let id = job.id;
        let (created, pending) = engine.start(job.clone()).await.unwrap();
        assert!(created);
        assert_eq!(pending.state, State::Indexing);
        assert_eq!(engine.fragment(id, 0).await, Err(StatusCode::CONFLICT));
        let cancelled = engine.cancel(id).await.unwrap();
        assert_eq!(cancelled.state, State::Cancelled);
        assert_eq!(cancelled.completed, 0);
        assert!(cancelled.durations_ns.is_empty());
        tokio::task::yield_now().await;
        assert_eq!(engine.status(id).await.unwrap(), cancelled);
        assert_eq!(engine.start(job).await.unwrap(), (false, cancelled.clone()));
        assert_eq!(engine.cancel(id).await.unwrap(), cancelled);
        assert_eq!(engine.init(id).await, Err(StatusCode::CONFLICT));
        assert_eq!(engine.fragment(id, 0).await, Err(StatusCode::CONFLICT));
    }

    async fn indexed(engine: &Engine, job: &Job) -> Status {
        assert!(engine.start(job.clone()).await.unwrap().0);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let status = engine.status(job.id).await.unwrap();
                if status.state != State::Indexing {
                    break status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_missing_source_fails_without_exposing_media_or_restarting() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let job = job();
        let status = indexed(&engine, &job).await;
        assert_eq!(status.state, State::Failed);
        assert_eq!(engine.init(job.id).await, Err(StatusCode::CONFLICT));
        assert_eq!(engine.start(job).await.unwrap(), (false, status));
    }

    // RFC 9559 §§5 and 10. The synthetic packet headers exercise worker
    // state, descriptor checks and byte delivery. They do not test decoding.
    fn sample(root: &Path) -> Job {
        fn element(id: u32, data: impl AsRef<[u8]>) -> Vec<u8> {
            let mut out = id.to_be_bytes()[id.leading_zeros() as usize / 8..].to_vec();
            out.extend((0x4000 | data.as_ref().len() as u16).to_be_bytes());
            out.extend(data.as_ref());
            out
        }
        let video = element(
            0xae,
            [
                element(0xd7, [1]),
                element(0x83, [1]),
                element(0x86, "V_MPEG4/ISO/AVC"),
                element(0x23e383, 1_000_000_000u32.to_be_bytes()),
                element(
                    0x63a2,
                    [
                        1, 66, 192, 13, 255, 225, 0, 7, 0x67, 66, 192, 13, 0xda, 0x25, 0x90, 1, 0,
                        4, 0x68, 0xce, 0x3c, 0x80,
                    ],
                ),
                element(0xe0, [element(0xb0, [32]), element(0xba, [32])].concat()),
            ]
            .concat(),
        );
        let audio = element(
            0xae,
            [
                element(0xd7, [2]),
                element(0x83, [2]),
                element(0x86, "A_AAC"),
                element(0x23e383, 32_000_000u32.to_be_bytes()),
                element(0x63a2, [0x12, 0x88]),
                element(0xe1, element(0xb5, 32_000f64.to_be_bytes())),
            ]
            .concat(),
        );
        let cluster = element(
            0x1f43b675,
            [
                element(0xe7, [0]),
                element(0xa3, [0x81, 0, 0, 0x80, 0, 0, 0, 4, 0x65, 0xb8, 0x40, 0x80]),
                element(0xa3, [0x82, 0, 0, 0x80, 0, 200, 0, 7]),
            ]
            .concat(),
        );
        let mut job = job();
        let file = root.join(&job.source);
        let tracks = element(0x1654ae6b, [video, audio].concat());
        let header = element(0x1a45dfa3, element(0x4282, "matroska"));
        let segment = element(0x18538067, [tracks, cluster].concat());
        fs::write(&file, [header, segment].concat()).unwrap();
        let meta = fs::metadata(file).unwrap();
        job.identity = Identity {
            device: meta.dev(),
            inode: meta.ino(),
            bytes: meta.len(),
            modified_ns: meta
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos() as i64,
        };
        job
    }

    #[tokio::test]
    async fn identical_fragment_reads_count_once_and_cancellation_removes_access() {
        let root = tempfile::tempdir().unwrap();
        let job = sample(root.path());
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let ready = indexed(&engine, &job).await;
        assert_eq!(ready.state, State::Ready);
        assert_eq!(ready.durations_ns, [1_000_000_000]);
        let id = job.id;
        assert!(!engine.init(id).await.unwrap().is_empty());
        assert_eq!(engine.fragment(id, 1).await, Err(StatusCode::NOT_FOUND));
        assert_eq!(engine.status(id).await.unwrap().completed, 0);
        let (a, b) = tokio::join!(engine.fragment(id, 0), engine.fragment(id, 0));
        let bytes = a.unwrap();
        assert!(!bytes.is_empty());
        assert_eq!(bytes, b.unwrap());
        assert_eq!(engine.status(id).await.unwrap().completed, 1);
        let cancelled = engine.cancel(id).await.unwrap();
        assert_eq!(
            (cancelled.state, cancelled.completed),
            (State::Cancelled, 0)
        );
        assert!(cancelled.durations_ns.is_empty());
        assert_eq!(engine.fragment(id, 0).await, Err(StatusCode::CONFLICT));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn cancellation_wakes_queued_requests_without_waiting_for_the_file_cursor() {
        let root = tempfile::tempdir().unwrap();
        let job = sample(root.path());
        let engine = Engine::new(root.path().canonicalize().unwrap());
        assert_eq!(indexed(&engine, &job).await.state, State::Ready);
        let (task, media) = {
            let jobs = engine.jobs.lock().await;
            let entry = &jobs[&job.id];
            let Phase::Ready(ready) = &entry.phase else {
                unreachable!()
            };
            (entry.task.clone(), ready.media.clone())
        };
        // Hold the real per-job cursor so the second request cannot finish.
        let cursor = media.lock().await;
        let mut queued = std::pin::pin!(engine.fragment(job.id, 0));
        tokio::select! {
            biased;
            _ = &mut queued => panic!("read completed while the cursor was held"),
            _ = tokio::task::yield_now() => (),
        }
        engine.cancel(job.id).await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(1), queued)
            .await
            .unwrap();
        assert_eq!(result, Err(StatusCode::CONFLICT));
        let mut input = Input {
            file: cursor.file.clone(),
            task,
        };
        assert!(input.rewind().is_err());
        let error = input.read(&mut [0]).unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::Interrupted);
    }

    #[tokio::test]
    async fn failures_cannot_fill_an_unbounded_history_or_displace_a_live_id() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let active = sample(root.path());
        assert_eq!(indexed(&engine, &active).await.state, State::Ready);
        for _ in 1..64 {
            let mut missing = job();
            missing.source = "missing.mkv".into();
            assert_eq!(indexed(&engine, &missing).await.state, State::Failed);
        }
        assert_eq!(
            engine.start(job()).await,
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        assert!(!engine.start(active).await.unwrap().0);
        engine
            .reap_at(Instant::now() + Duration::from_secs(21))
            .await;
        assert!(engine.start(job()).await.unwrap().0);
    }

    #[tokio::test]
    async fn external_symlinks_and_changed_identities_never_supply_bytes() {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let linked = sample(external.path());
        let path = root.path().join(&linked.source);
        symlink(external.path().join(&linked.source), &path).unwrap();
        assert_eq!(indexed(&engine, &linked).await.state, State::Failed);
        fs::remove_file(&path).unwrap();
        let job = sample(root.path());
        let mut stale = job.clone();
        stale.id = Uuid::new_v4();
        stale.identity.modified_ns += 1;
        assert_eq!(indexed(&engine, &stale).await.state, State::Failed);
        assert_eq!(indexed(&engine, &job).await.state, State::Ready);
        fs::rename(&path, root.path().join("old.mkv")).unwrap();
        sample(root.path());
        assert_eq!(engine.init(job.id).await, Err(StatusCode::CONFLICT));
        assert_eq!(engine.status(job.id).await.unwrap().state, State::Failed);
        let new = sample(root.path());
        assert_eq!(indexed(&engine, &new).await.state, State::Ready);
        fs::write(&path, b"truncated").unwrap();
        assert_eq!(engine.fragment(new.id, 0).await, Err(StatusCode::CONFLICT));
    }

    async fn age(engine: &Engine, id: Uuid, seconds: u64) {
        engine.jobs.lock().await.get_mut(&id).unwrap().touched -= Duration::from_secs(seconds);
    }

    #[tokio::test]
    async fn status_and_duplicate_start_cannot_revive_an_idle_job_before_the_next_sweep() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let mut job = sample(root.path());
        assert_eq!(indexed(&engine, &job).await.state, State::Ready);
        age(&engine, job.id, 90).await;
        assert_eq!(engine.status(job.id).await.unwrap().state, State::Cancelled);

        job.id = Uuid::new_v4();
        assert_eq!(indexed(&engine, &job).await.state, State::Ready);
        age(&engine, job.id, 90).await;
        let (created, status) = engine.start(job).await.unwrap();
        assert!(!created);
        assert_eq!(status.state, State::Cancelled);
    }

    #[tokio::test]
    async fn expired_media_cannot_be_read_before_the_next_sweep() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let mut job = sample(root.path());
        assert_eq!(indexed(&engine, &job).await.state, State::Ready);
        age(&engine, job.id, 90).await;
        assert_eq!(engine.init(job.id).await.err(), Some(StatusCode::CONFLICT));
        job.id = Uuid::new_v4();
        assert_eq!(indexed(&engine, &job).await.state, State::Ready);
        age(&engine, job.id, 90).await;
        assert_eq!(
            engine.fragment(job.id, 0).await.err(),
            Some(StatusCode::CONFLICT)
        );
    }

    #[tokio::test]
    async fn a_read_finishing_after_the_idle_deadline_must_discard_its_bytes() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let job = sample(root.path());
        assert_eq!(indexed(&engine, &job).await.state, State::Ready);
        let cursor = {
            let jobs = engine.jobs.lock().await;
            let Phase::Ready(ready) = &jobs[&job.id].phase else {
                unreachable!()
            };
            ready.media.clone()
        };
        let held = cursor.lock().await;
        let mut read = std::pin::pin!(engine.fragment(job.id, 0));
        tokio::select! {
            biased;
            _ = &mut read => panic!("read completed while the cursor was held"),
            _ = tokio::task::yield_now() => (),
        }
        age(&engine, job.id, 90).await;
        drop(held);
        assert_eq!(read.await.err(), Some(StatusCode::CONFLICT));
        assert_eq!(engine.status(job.id).await.unwrap().state, State::Cancelled);
    }

    #[tokio::test]
    async fn cancel_cannot_extend_an_expired_tombstone_before_the_next_sweep() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let job = sample(root.path());
        assert_eq!(indexed(&engine, &job).await.state, State::Ready);
        engine.cancel(job.id).await.unwrap();
        age(&engine, job.id, 20).await;
        assert_eq!(engine.cancel(job.id).await, Err(StatusCode::NOT_FOUND));
    }

    #[tokio::test]
    async fn capacity_preserves_duplicate_lookup_and_expired_tombstones_are_removed() {
        // The current-thread executor queues indexers until the first yield.
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::new(root.path().canonicalize().unwrap());
        let request = job();
        engine.start(request.clone()).await.unwrap();
        for _ in 1..8 {
            engine.start(job()).await.unwrap();
        }
        assert_eq!(
            engine.start(job()).await,
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        assert!(!engine.start(request.clone()).await.unwrap().0);
        let now = Instant::now();
        engine.reap_at(now + Duration::from_secs(89)).await;
        assert_eq!(
            engine.status(request.id).await.unwrap().state,
            State::Indexing
        );
        engine.reap_at(now + Duration::from_secs(91)).await;
        assert_eq!(
            engine.status(request.id).await.unwrap().state,
            State::Cancelled
        );
        engine.reap_at(now + Duration::from_secs(112)).await;
        assert_eq!(engine.status(request.id).await, Err(StatusCode::NOT_FOUND));
    }
}
