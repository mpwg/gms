// SPDX-License-Identifier: AGPL-3.0-or-later

//! Private HTTP/1.1 client for the transcoder's versioned Unix socket protocol.

use axum::http::request::Builder;
use gms_types::{
    Component,
    jobs::{Health, Job, MAX_SEGMENTS, State, Status, VERSION},
};
use http_body_util::{BodyExt, Full};
use hyper::{
    Request, Response, StatusCode, Version,
    body::{Body, Bytes, Incoming},
    client::conn::http1,
    header::{
        CONNECTION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HOST,
        TRANSFER_ENCODING,
    },
};
use hyper_util::rt::TokioIo;
use std::{path::PathBuf, time::Duration};
use tokio::{net::UnixStream, time::timeout};
use uuid::Uuid;

const JSON: &str = "application/json";
const MAX_STATUS: usize = 1024 * 1024;
const MAX_MEDIA: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    NotFound,
    Conflict,
    Version,
    Capacity,
    Protocol,
    Unavailable,
}

#[derive(Clone)]
pub struct Worker {
    socket: PathBuf,
}

impl Worker {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    pub(crate) async fn health(&self) -> Result<(), Error> {
        let body = self.send(Request::get("/v1/health"), None, JSON).await?;
        if !body.trim_ascii_start().starts_with(b"{") {
            return Err(Error::Protocol);
        }
        let health: Health = serde_json::from_slice(&body).map_err(|_| Error::Protocol)?;
        if health.component != Component::Transcoder.binary_name() || health.version != VERSION {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    pub async fn start(&self, job: &Job) -> Result<Status, Error> {
        if job.version != VERSION {
            return Err(Error::Version);
        }
        let body = self
            .send(Request::post("/v1/jobs"), Some(job), JSON)
            .await?;
        status(job.id, &body)
    }

    pub async fn status(&self, id: Uuid) -> Result<Status, Error> {
        let body = self
            .send(Request::get(format!("/v1/jobs/{id}")), None, JSON)
            .await?;
        status(id, &body)
    }

    pub async fn cancel(&self, id: Uuid) -> Result<Status, Error> {
        let body = self
            .send(Request::delete(format!("/v1/jobs/{id}")), None, JSON)
            .await?;
        status(id, &body)
    }

    pub async fn init(&self, id: Uuid) -> Result<Vec<u8>, Error> {
        self.send(
            Request::get(format!("/v1/jobs/{id}/init")),
            None,
            "video/mp4",
        )
        .await
    }

    pub async fn fragment(&self, id: Uuid, index: u32) -> Result<Vec<u8>, Error> {
        self.send(
            Request::get(format!("/v1/jobs/{id}/segments/{index}")),
            None,
            "video/iso.segment",
        )
        .await
    }

    async fn send(
        &self,
        mut builder: Builder,
        job: Option<&Job>,
        kind: &str,
    ) -> Result<Vec<u8>, Error> {
        let data = if let Some(job) = job {
            builder = builder.header(CONTENT_TYPE, JSON);
            serde_json::to_vec(job).map_err(|_| Error::Invalid)?
        } else {
            Vec::new()
        };
        let request = builder
            .header(HOST, "localhost")
            .header(CONNECTION, "close")
            .body(Full::new(Bytes::from(data)))
            .map_err(|_| Error::Invalid)?;
        timeout(Duration::from_secs(10), async {
            let socket = timeout(Duration::from_secs(1), UnixStream::connect(&self.socket))
                .await
                .map_err(|_| Error::Unavailable)?
                .map_err(|_| Error::Unavailable)?;
            let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
                .await
                .map_err(|_| Error::Unavailable)?;
            // Poll both sides in this task. A timeout or caller cancellation
            // drops the driver and its socket even if the worker has stalled.
            let read = async move {
                let response = sender
                    .send_request(request)
                    .await
                    .map_err(|_| Error::Unavailable)?;
                receive(response, job.is_some(), kind).await
            };
            let (data, ()) = tokio::try_join!(read, async {
                connection.await.map_err(|_| Error::Unavailable)
            })?;
            Ok(data)
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }
}

fn status(id: Uuid, bytes: &[u8]) -> Result<Status, Error> {
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(Error::Protocol);
    }
    let value: Status = serde_json::from_slice(bytes).map_err(|_| Error::Protocol)?;
    let durations = &value.durations_ns;
    if value.id != id
        || value.version != VERSION
        || durations.len() > MAX_SEGMENTS
        || value.completed as usize > durations.len()
        || (value.state == State::Indexing && value.completed != 0)
        || (value.state == State::Ready && durations.is_empty())
        || durations.contains(&0)
        || durations
            .iter()
            .copied()
            .try_fold(value.first_ns, u64::checked_add)
            .is_none()
    {
        return Err(Error::Protocol);
    }
    Ok(value)
}

async fn receive(response: Response<Incoming>, start: bool, kind: &str) -> Result<Vec<u8>, Error> {
    if response.version() != Version::HTTP_11 {
        return Err(Error::Protocol);
    }
    match response.status() {
        StatusCode::OK => (),
        StatusCode::CREATED if start => (),
        StatusCode::BAD_REQUEST => return Err(Error::Invalid),
        StatusCode::NOT_FOUND => return Err(Error::NotFound),
        StatusCode::CONFLICT => return Err(Error::Conflict),
        StatusCode::UNPROCESSABLE_ENTITY => return Err(Error::Version),
        StatusCode::TOO_MANY_REQUESTS => return Err(Error::Capacity),
        _ => return Err(Error::Protocol),
    }
    let headers = response.headers();
    let mut types = headers.get_all(CONTENT_TYPE).iter();
    let actual = types
        .next()
        .ok_or(Error::Protocol)?
        .to_str()
        .map_err(|_| Error::Protocol)?;
    let matches = actual.eq_ignore_ascii_case(kind)
        || (kind == JSON && actual.eq_ignore_ascii_case("application/json; charset=utf-8"));
    // RFC 9112 §6.3. EOF alone cannot distinguish a complete response
    // from one interrupted by a worker exit.
    let mut encodings = headers.get_all(TRANSFER_ENCODING).iter();
    let framed = match encodings.next() {
        Some(value) => {
            value.as_bytes().eq_ignore_ascii_case(b"chunked")
                && encodings.next().is_none()
                && !headers.contains_key(CONTENT_LENGTH)
        }
        None => headers.contains_key(CONTENT_LENGTH),
    };
    let limit = if kind == JSON { MAX_STATUS } else { MAX_MEDIA };
    if !matches
        || types.next().is_some()
        || !framed
        || headers.contains_key(CONTENT_RANGE)
        || headers.contains_key(CONTENT_ENCODING)
        || response.body().size_hint().lower() > limit as u64
    {
        return Err(Error::Protocol);
    }
    let mut body = response.into_body();
    let mut data = Vec::new();
    while let Some(frame) = body.frame().await {
        let chunk = frame
            .map_err(|_| Error::Protocol)?
            .into_data()
            .map_err(|_| Error::Protocol)?;
        if chunk.len() > limit - data.len() {
            return Err(Error::Protocol);
        }
        data.extend_from_slice(&chunk);
    }
    if data.is_empty() {
        return Err(Error::Protocol);
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gms_types::jobs::{Identity, State, Target};
    use serde_json::{Value, json};
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
        task::JoinHandle,
    };

    const ID: &str = "00000000-0000-4000-8000-000000000001";

    fn ready() -> Value {
        json!({"version":1,"id":ID,"state":"ready","completed":1,
               "first_ns":500,"durations_ns":[1000,2000]})
    }

    fn response(code: u16, kind: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {code} Test\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    fn socket() -> (tempfile::TempDir, UnixListener, Worker) {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("worker");
        let listener = UnixListener::bind(&path).unwrap();
        (dir, listener, Worker::new(path))
    }

    // One exchange on an isolated socket. Capture the request independently of
    // the client, including bodies on a persistent HTTP/1.1 connection.
    fn peer(response: String) -> (Worker, JoinHandle<String>) {
        let (dir, listener, client) = socket();
        let task = tokio::spawn(async move {
            let _dir = dir;
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut request).await.unwrap(), 0);
            }
            let length = request
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .map_or(0, |(_, value)| value.trim().parse().unwrap());
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).await.unwrap();
            request.push_str(std::str::from_utf8(&bytes).unwrap());
            // A client may reject oversized responses before all bytes arrive.
            let _ = reader.get_mut().write_all(response.as_bytes()).await;
            request
        });
        (client, task)
    }

    #[tokio::test]
    async fn health_rejects_other_services_and_wrong_protocol_versions() {
        for reply in [
            response(404, JSON, ""),
            response(200, JSON, r#"{"component":"gms-server","version":1}"#),
            response(200, JSON, r#"{"component":"gms-transcoder","version":2}"#),
            response(
                200,
                JSON,
                r#"{"component":"gms-transcoder","version":1,"jobs":[]}"#,
            ),
            response(200, JSON, r#"["gms-transcoder",1]"#),
        ] {
            let (client, request) = peer(reply);
            assert!(client.health().await.is_err());
            let request = request.await.unwrap();
            assert!(request.starts_with("GET /v1/health HTTP/1.1\r\n"));
            assert!(request.ends_with("\r\n\r\n"));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn starting_and_repeating_a_job_sends_only_the_v1_job() {
        let job = Job {
            version: 1,
            id: ID.parse().unwrap(),
            source: "films/example.mkv".into(),
            identity: Identity {
                device: 1,
                inode: 2,
                bytes: 4800,
                modified_ns: 9,
            },
            video: 1,
            audio: 3,
            start_ns: 500,
            target: Target::FragmentedMp4,
        };
        for code in [201, 200] {
            let (client, request) = peer(response(code, "application/json", &ready().to_string()));
            let status = client.clone().start(&job).await.unwrap();
            assert_eq!(status.id, job.id);
            assert_eq!(status.state, State::Ready);
            assert_eq!(status.completed, 1);
            assert_eq!(status.first_ns, 500);
            assert_eq!(status.durations_ns, [1000, 2000]);
            let request = request.await.unwrap();
            let (headers, body) = request.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with("POST /v1/jobs HTTP/1.1\r\n"));
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("content-type: application/json")
            );
            assert!(!headers.to_ascii_lowercase().contains("authorization"));
            assert_eq!(
                serde_json::from_str::<Value>(body).unwrap(),
                json!({
                    "version":1,"id":ID,"source":"films/example.mkv",
                    "identity":{"device":1,"inode":2,"bytes":4800,"modified_ns":9},
                    "video":1,"audio":3,"start_ns":500,"target":"fragmented_mp4"
                })
            );
        }
    }

    #[tokio::test]
    async fn status_and_cancel_use_the_requested_id_and_allow_empty_progress() {
        let id = ID.parse().unwrap();
        for (method, state, expected) in [
            ("GET", "indexing", State::Indexing),
            ("DELETE", "cancelled", State::Cancelled),
        ] {
            let data = json!({"version":1,"id":ID,"state":state,"completed":0,"first_ns":0,"durations_ns":[]});
            let (client, request) = peer(response(
                200,
                "application/json; charset=utf-8",
                &data.to_string(),
            ));
            let status = if method == "GET" {
                client.status(id).await
            } else {
                client.cancel(id).await
            };
            assert_eq!(status.unwrap().state, expected);
            assert!(
                request
                    .await
                    .unwrap()
                    .starts_with(&format!("{method} /v1/jobs/{ID} HTTP/1.1\r\n"))
            );
        }
    }

    #[tokio::test]
    async fn init_and_zero_based_fragments_preserve_raw_bytes() {
        let id = ID.parse().unwrap();
        let (client, request) = peer(response(200, "video/mp4", "\0init"));
        assert_eq!(client.init(id).await.unwrap(), b"\0init");
        assert!(
            request
                .await
                .unwrap()
                .starts_with(&format!("GET /v1/jobs/{ID}/init HTTP/1.1\r\n"))
        );
        let (client, request) = peer(
            concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: video/iso.segment\r\n",
                "Transfer-Encoding: chunked\r\n\r\n2\r\n\0a\r\n2\r\nbc\r\n0\r\n\r\n"
            )
            .into(),
        );
        assert_eq!(client.fragment(id, 0).await.unwrap(), b"\0abc");
        assert!(
            request
                .await
                .unwrap()
                .starts_with(&format!("GET /v1/jobs/{ID}/segments/0 HTTP/1.1\r\n"))
        );
    }

    #[tokio::test]
    async fn rejects_wrong_job_version_or_inconsistent_progress() {
        for (key, value) in [
            ("id", json!("00000000-0000-4000-8000-000000000002")),
            ("version", json!(2)),
            ("unexpected", json!(1)),
            ("completed", json!(3)),
            ("state", json!("indexing")),
            ("durations_ns", json!([0])),
            ("durations_ns", json!([u64::MAX])),
            ("durations_ns", json!(vec![1; 16_385])),
        ] {
            let mut status = ready();
            status[key] = value;
            let (client, request) = peer(response(200, "application/json", &status.to_string()));
            assert_eq!(
                client.status(ID.parse().unwrap()).await,
                Err(Error::Protocol),
                "{key}"
            );
            request.await.unwrap();
        }
    }

    #[tokio::test]
    async fn maps_worker_rejections_and_never_accepts_redirects_or_created_on_get() {
        for (code, expected) in [
            (400, Error::Invalid),
            (404, Error::NotFound),
            (409, Error::Conflict),
            (422, Error::Version),
            (429, Error::Capacity),
            (302, Error::Protocol),
            (201, Error::Protocol),
        ] {
            let (client, request) = peer(response(code, "application/json", &ready().to_string()));
            assert_eq!(
                client.status(ID.parse().unwrap()).await,
                Err(expected),
                "{code}"
            );
            request.await.unwrap();
        }
    }

    #[tokio::test]
    async fn rejects_ambiguous_partial_or_unbounded_media() {
        let id = ID.parse().unwrap();
        for reply in [
            response(200, "video/mp4", "wrong resource"),
            response(200, "video/iso.segment", ""),
            response(200, "video/iso.segment\r\nContent-Type: text/html", "mixed"),
            response(
                200,
                "video/iso.segment\r\nContent-Range: bytes 0-2/10",
                "abc",
            ),
            response(200, "video/iso.segment\r\nContent-Encoding: gzip", "abc"),
            "HTTP/1.1 200 OK\r\nContent-Type: video/iso.segment\r\n\r\nunframed".into(),
        ] {
            let (client, request) = peer(reply);
            assert_eq!(client.fragment(id, 3).await, Err(Error::Protocol));
            request.await.unwrap();
        }
    }

    #[tokio::test]
    async fn oversized_media_is_rejected_before_receiving_the_body() {
        let (_dir, listener, client) = socket();
        let peer = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert_eq!(socket.read_u8().await.unwrap(), b'G');
            socket
                .write_all(
                    concat!(
                        "HTTP/1.1 200 OK\r\nContent-Type: video/iso.segment\r\n",
                        "Content-Length: 67108865\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            socket.read_to_end(&mut Vec::new()).await.unwrap();
        };
        timeout(Duration::from_secs(2), async {
            let ((), result) = tokio::join!(peer, client.fragment(ID.parse().unwrap(), 1));
            assert_eq!(result, Err(Error::Protocol));
        })
        .await
        .expect("waited for an oversized body");
    }

    #[tokio::test]
    async fn enforces_the_status_limit_while_streaming_valid_json() {
        let mut body = ready().to_string();
        body.push_str(&" ".repeat(1_048_576 - body.len()));
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n100000\r\n{body}\r\n1\r\n \r\n0\r\n\r\n"
        );
        let (client, request) = peer(reply);
        assert_eq!(
            client.status(ID.parse().unwrap()).await,
            Err(Error::Protocol)
        );
        request.await.unwrap();
    }

    #[tokio::test]
    async fn cancelling_a_stalled_request_drops_its_socket() {
        let (_dir, listener, client) = socket();
        let mut socket = tokio::select! {
            result = client.status(ID.parse().unwrap()) => panic!("unexpected response {result:?}"),
            socket = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert_eq!(socket.read_u8().await.unwrap(), b'G');
                socket
            } => socket,
        };
        let mut rest = Vec::new();
        timeout(Duration::from_secs(2), socket.read_to_end(&mut rest))
            .await
            .expect("socket remained open after cancellation")
            .unwrap();
    }
}
