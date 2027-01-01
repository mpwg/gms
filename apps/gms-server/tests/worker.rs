// SPDX-License-Identifier: AGPL-3.0-or-later

//! Exercise the real standalone worker from the same client that serves HLS.

#[path = "support/worker.rs"]
mod worker;

use gms_server::worker::{Error, Worker};
use gms_types::jobs::{Identity, Job, State, Status, Target, VERSION};
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::Path,
    time::{Duration, UNIX_EPOCH},
};
use uuid::Uuid;

fn original(path: &Path) -> Job {
    let file = path.metadata().unwrap();
    Job {
        version: VERSION,
        id: Uuid::new_v4(),
        source: path.file_name().unwrap().to_str().unwrap().into(),
        identity: Identity {
            device: file.dev(),
            inode: file.ino(),
            bytes: file.len(),
            modified_ns: file
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                .try_into()
                .unwrap(),
        },
        start_ns: 4_000_000_000,
        video: 1,
        audio: 3,
        target: Target::FragmentedMp4,
    }
}

async fn indexed(client: &Worker, id: Uuid) -> Status {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = client.status(id).await.unwrap();
            if status.state != State::Indexing {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("indexing timed out")
}

#[tokio::test]
async fn the_worker_serves_one_copy_of_the_selected_interval_until_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("sample.mkv");
    let source = worker::fixture();
    fs::write(&path, &source).unwrap();
    let process = worker::Running::start(&root);
    let client = Worker::new(process.socket());
    let job = original(&path);
    let id = job.id;
    let (a, b) = tokio::join!(client.start(&job), client.start(&job));
    assert_eq!((a.unwrap().id, b.unwrap().id), (id, id));
    let status = indexed(&client, id).await;
    assert_eq!(status.state, State::Ready);
    assert_eq!(status.first_ns, 4_000_000_000);
    assert_eq!(status.durations_ns, [4_000_000_000]);
    assert_eq!(status.completed, 0);
    let init = client.init(id).await.unwrap();
    assert_eq!(&init[4..8], b"ftyp");
    let (first, second) = tokio::join!(client.fragment(id, 0), client.fragment(id, 0));
    let part = first.unwrap();
    assert!(part == second.unwrap());
    assert_eq!(&part[4..8], b"styp");
    // All remaining 125 audio packets belong to track 3, including the
    // packet spanning the four-second sync frame. Track 2 has gain 100.
    assert!(part.ends_with(&[0x00, 0xca, 0x00, 0x07].repeat(125)));
    assert_eq!(client.status(id).await.unwrap().completed, 1);
    assert_eq!(client.fragment(id, 1).await, Err(Error::NotFound));
    let mut invalid = job.clone();
    invalid.id = Uuid::new_v4();
    invalid.version += 1;
    assert_eq!(client.start(&invalid).await, Err(Error::Version));
    assert_eq!(client.status(invalid.id).await, Err(Error::NotFound));
    assert_eq!(client.cancel(id).await.unwrap().state, State::Cancelled);
    assert_eq!(client.start(&job).await.unwrap().state, State::Cancelled);
    assert_eq!(client.init(id).await, Err(Error::Conflict));
    assert_eq!(client.fragment(id, 0).await, Err(Error::Conflict));
    assert_eq!(fs::read(path).unwrap(), source);
    drop(process);
    assert_eq!(client.status(id).await, Err(Error::Unavailable));
    let next = worker::Running::start(&root);
    let client = Worker::new(next.socket());
    assert_eq!(client.status(id).await, Err(Error::NotFound));
}

#[tokio::test]
async fn a_known_valid_source_outside_the_mount_is_not_readable() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().canonicalize().unwrap();
    let root = parent.join("media");
    fs::create_dir(&root).unwrap();
    let path = parent.join("private.mkv");
    fs::write(&path, worker::fixture()).unwrap();
    let process = worker::Running::start(&root);
    let client = Worker::new(process.socket());
    let mut job = original(&path);
    job.source = "../private.mkv".into();
    assert_eq!(client.start(&job).await, Err(Error::Invalid));
    assert_eq!(client.status(job.id).await, Err(Error::NotFound));
    symlink(path, root.join("link.mkv")).unwrap();
    job.source = "link.mkv".into();
    client.start(&job).await.unwrap();
    assert_eq!(indexed(&client, job.id).await.state, State::Failed);
    assert_eq!(client.init(job.id).await, Err(Error::Conflict));
}
