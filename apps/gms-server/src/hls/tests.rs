// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{Error, Hls, Playback, Source};
use std::{
    collections::HashSet,
    fs,
    os::unix::fs::MetadataExt,
    time::{Duration, UNIX_EPOCH},
};
use uuid::Uuid;

#[path = "../../tests/support/worker.rs"]
mod worker;

#[tokio::test]
async fn health_distinguishes_a_running_worker_from_a_stopped_process() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let process = worker::Running::start(&root);
    let hls = Hls::new(root, process.socket());
    assert!(hls.reachable().await);
    drop(process);
    assert!(!hls.reachable().await);
}

#[tokio::test]
async fn health_drops_a_stalled_socket_before_the_normal_job_timeout() {
    use tokio::{io::AsyncReadExt, net::UnixListener, time::timeout};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("worker");
    let listener = UnixListener::bind(&path).unwrap();
    let hls = Hls::new(dir.path().into(), path);
    timeout(Duration::from_secs(1), async {
        assert!(!hls.reachable().await);
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = String::new();
        socket.read_to_string(&mut request).await.unwrap();
        assert!(request.starts_with("GET /v1/health HTTP/1.1\r\n"));
    })
    .await
    .expect("health check waited for the stalled worker or left its socket open");
}

#[tokio::test]
async fn overview_observes_ready_generations_without_starting_or_extending_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("pulses.mkv");
    fs::write(&path, worker::fixture()).unwrap();
    let file = path.metadata().unwrap();
    let source = Source {
        id: Uuid::new_v4(),
        can_download: false,
        has_parts: false,
        has_subtitle_uploads: false,
        edition_id: Uuid::new_v4(),
        name: "Original".into(),
        root: root.to_str().unwrap().into(),
        relative_path: "pulses.mkv".into(),
        fs_device: file.dev() as i64,
        fs_inode: file.ino() as i64,
        byte_length: file.len() as i64,
        modified_ns: file
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            .try_into()
            .unwrap(),
        duration_ns: Some(8_000_000_000),
    };
    let process = worker::Running::start(&root);
    let hls = Hls::new(root, process.socket());
    let play = Playback {
        actor: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        item_id: Uuid::new_v4(),
        file_id: source.id,
        play_session_id: Uuid::new_v4(),
    };

    for start in [0, 4_000_000_000] {
        let job = hls.plan(&source, 1, 3, start).unwrap();
        let id = job.id;
        hls.register(play, job, start != 0).await.unwrap();
        // Even a seek with the same playback ID needs its own successful start.
        assert!(hls.active_remuxes().await.is_empty());
        assert_eq!(hls.worker.status(id).await, Err(Error::NotFound));
        let current = hls
            .lookup(
                play.play_session_id,
                id,
                play.actor,
                play.session_id,
                play.item_id,
            )
            .await
            .unwrap();
        hls.ready(&current).await.unwrap();
        assert_eq!(
            hls.active_remuxes().await,
            HashSet::from([play.play_session_id])
        );
    }
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    assert_eq!(
        hls.active_remuxes().await,
        HashSet::from([play.play_session_id])
    );
    tokio::time::advance(Duration::from_secs(30)).await;
    assert!(hls.active_remuxes().await.is_empty());
}
