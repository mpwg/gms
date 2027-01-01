// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only API v3 snapshots from explicitly configured private managers.

use std::{
    fmt,
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use gms_store::managed::{Service, Snapshot};
use http_body_util::{BodyExt, Empty};
use hyper::{
    Request, StatusCode,
    body::{Body, Bytes},
    client::conn::http1,
    header::{CONTENT_RANGE, HOST, HeaderValue},
};
use hyper_util::rt::TokioIo;
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, SeqAccess, Visitor},
};
use serde_json::value::RawValue;
use tokio::{
    net::{TcpStream, lookup_host},
    time::timeout,
};
use url::{Position, Url};

const MAX_BYTES: usize = 64 * 1024 * 1024;
const REQUEST_TIME: Duration = Duration::from_secs(10);
const SNAPSHOT_TIME: Duration = Duration::from_secs(15 * 60);

#[derive(Debug)]
pub(super) struct Error;

fn private(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
    }
}

fn endpoint(origin: &str, api_key: &str) -> Result<(Url, HeaderValue), Error> {
    // Reject ambiguous forms before URL parsing can normalize them away.
    if !origin.starts_with("http://")
        || origin.starts_with("http:///")
        || origin.contains(['@', '?', '#', '\\', '%'])
        || origin.chars().any(|c| c.is_control() || c.is_whitespace())
        || origin.split('/').any(|p| matches!(p, "." | ".."))
        || api_key.is_empty()
        || !api_key.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Error);
    }
    let url = Url::parse(origin).map_err(|_| Error)?;
    if url.port() == Some(0) || host(&url)?.parse::<IpAddr>().is_ok_and(|ip| !private(ip)) {
        return Err(Error);
    }
    let mut key = HeaderValue::from_str(api_key).map_err(|_| Error)?;
    key.set_sensitive(true);
    Ok((url, key))
}

fn host(url: &Url) -> Result<&str, Error> {
    Ok(url.host_str().ok_or(Error)?.trim_matches(['[', ']']))
}

pub(super) fn validate(origin: &str, api_key: &str) -> Result<(), Error> {
    endpoint(origin, api_key).map(|_| ())
}

struct Client {
    url: Url,
    key: HeaderValue,
    addresses: Vec<SocketAddr>,
    remaining: usize,
}

impl Client {
    async fn new(origin: &str, api_key: &str, remaining: usize) -> Result<Self, Error> {
        let (url, key) = endpoint(origin, api_key)?;
        let address = (host(&url)?, url.port_or_known_default().ok_or(Error)?);
        // Check the entire answer once and connect only to those addresses.
        let addresses: Vec<_> = timeout(REQUEST_TIME, lookup_host(address))
            .await
            .map_err(|_| Error)?
            .map_err(|_| Error)?
            .collect();
        if addresses.is_empty() || addresses.iter().any(|a| !private(a.ip())) {
            return Err(Error);
        }
        Ok(Self {
            url,
            key,
            addresses,
            remaining,
        })
    }

    async fn get(&mut self, resource: &str) -> Result<Vec<u8>, Error> {
        timeout(REQUEST_TIME, self.request(resource))
            .await
            .map_err(|_| Error)?
    }

    async fn request(&mut self, resource: &str) -> Result<Vec<u8>, Error> {
        let prefix = self.url.path().trim_end_matches('/');
        let request = Request::get(format!("{prefix}/api/v3/{resource}"))
            .header(HOST, &self.url[Position::BeforeHost..Position::AfterPort])
            .header("X-Api-Key", self.key.clone())
            .body(Empty::<Bytes>::new())
            .map_err(|_| Error)?;
        let stream = TcpStream::connect(&self.addresses[..])
            .await
            .map_err(|_| Error)?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| Error)?;
        let remaining = &mut self.remaining;
        // Keep both futures in the caller so timeout drops the socket too.
        let read = async move {
            let response = sender.send_request(request).await.map_err(|_| Error)?;
            if response.status() != StatusCode::OK
                || response.headers().contains_key(CONTENT_RANGE)
                || response.body().size_hint().lower() > *remaining as u64
            {
                return Err(Error);
            }
            let mut body = response.into_body();
            let mut bytes = Vec::new();
            while let Some(frame) = body.frame().await {
                if let Ok(data) = frame.map_err(|_| Error)?.into_data() {
                    *remaining = remaining.checked_sub(data.len()).ok_or(Error)?;
                    bytes.extend_from_slice(&data);
                }
            }
            Ok(bytes)
        };
        let (bytes, ()) = tokio::try_join!(read, async { connection.await.map_err(|_| Error) })?;
        Ok(bytes)
    }
}

// Visit one borrowed object at a time. Preserve duplicate fields and original
// number representations for the store's complete, typed validation.
fn records(bytes: &[u8], visit: impl FnMut(&str) -> Result<(), Error>) -> Result<(), Error> {
    struct Rows<F>(F);
    impl<'de, F: FnMut(&str) -> Result<(), Error>> Visitor<'de> for Rows<F> {
        type Value = ();

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an array of objects")
        }

        fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<(), A::Error> {
            while let Some(raw) = seq.next_element::<&RawValue>()? {
                if !raw.get().starts_with('{') || (self.0)(raw.get()).is_err() {
                    return Err(serde::de::Error::custom("invalid manager record"));
                }
            }
            Ok(())
        }
    }
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    deserializer
        .deserialize_seq(Rows(visit))
        .map_err(|_| Error)?;
    deserializer.end().map_err(|_| Error)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resource {
    id: i32,
    has_file: Option<bool>,
    movie_file_id: Option<i32>,
    movie_file: Option<IgnoredAny>,
}

fn required_ids(index: &[u8], service: Service) -> Result<Vec<i32>, Error> {
    let mut ids = Vec::new();
    records(index, |raw| {
        let row: Resource = serde_json::from_str(raw).map_err(|_| Error)?;
        if row.id <= 0 {
            return Err(Error);
        }
        if service == Service::Sonarr
            || (row.movie_file.is_none()
                && (row.has_file == Some(true) || row.movie_file_id.is_some_and(|id| id > 0)))
        {
            ids.push(row.id);
        }
        Ok(())
    })?;
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Child {
    id: i32,
    movie_id: Option<i32>,
    series_id: Option<i32>,
}

fn append(target: &mut Vec<u8>, bytes: &[u8], service: Service, owner: i32) -> Result<(), Error> {
    let before = target.len();
    records(bytes, |raw| {
        let row: Child = serde_json::from_str(raw).map_err(|_| Error)?;
        let actual = match service {
            Service::Radarr => row.movie_id,
            Service::Sonarr => row.series_id,
        };
        if row.id <= 0 || actual != Some(owner) {
            return Err(Error);
        }
        if target.len() > 1 {
            target.push(b',');
        }
        target.extend_from_slice(raw.as_bytes());
        Ok(())
    })?;
    if service == Service::Radarr && target.len() == before {
        return Err(Error);
    }
    Ok(())
}

/// Verify one API v3 status response, discarding all remote details.
pub(super) async fn check(origin: &str, api_key: &str, service: Service) -> Result<(), Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct System {
        app_name: String,
    }

    let bytes = timeout(REQUEST_TIME, async {
        Client::new(origin, api_key, 64 * 1024)
            .await?
            .get("system/status")
            .await
    })
    .await
    .map_err(|_| Error)??;
    // Serde also accepts positional arrays for structs. The status has to
    // identify the configured product by its named property.
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(Error);
    }
    let status: System = serde_json::from_slice(&bytes).map_err(|_| Error)?;
    let expected = match service {
        Service::Radarr => "Radarr",
        Service::Sonarr => "Sonarr",
    };
    status
        .app_name
        .eq_ignore_ascii_case(expected)
        .then_some(())
        .ok_or(Error)
}

pub(super) async fn fetch(
    origin: &str,
    api_key: &str,
    service: Service,
) -> Result<Snapshot, Error> {
    timeout(
        SNAPSHOT_TIME,
        fetch_limited(origin, api_key, service, MAX_BYTES),
    )
    .await
    .map_err(|_| Error)?
}

async fn fetch_limited(
    origin: &str,
    api_key: &str,
    service: Service,
    budget: usize,
) -> Result<Snapshot, Error> {
    let mut client = Client::new(origin, api_key, budget).await?;
    let resource = match service {
        Service::Radarr => "movie",
        Service::Sonarr => "series",
    };
    let index = client.get(resource).await?;
    let ids = required_ids(&index, service)?;
    let mut files = vec![b'['];
    let mut episodes = vec![b'['];
    // Even when the index needs no more requests, the empty arrays in the
    // snapshot still count towards the budget.
    let empty_bytes = match service {
        Service::Radarr => 2,
        Service::Sonarr => 4,
    };
    if ids.is_empty() && client.remaining < empty_bytes {
        return Err(Error);
    }
    for id in ids {
        let file_path = match service {
            Service::Radarr => format!("moviefile?movieId={id}"),
            Service::Sonarr => {
                let rows = client.get(&format!("episode?seriesId={id}")).await?;
                append(&mut episodes, &rows, service, id)?;
                format!("episodefile?seriesId={id}")
            }
        };
        let rows = client.get(&file_path).await?;
        append(&mut files, &rows, service, id)?;
    }
    files.push(b']');
    episodes.push(b']');
    Ok(match service {
        Service::Radarr => Snapshot::Radarr {
            movies: index,
            files,
        },
        Service::Sonarr => Snapshot::Sonarr {
            series: index,
            episodes,
            files,
        },
    })
}

#[cfg(test)]
mod tests {
    // #48/#49. Synthetic GET responses model the published API v3 specs:
    // https://raw.githubusercontent.com/Radarr/Radarr/v7.1.2.11103/src/Radarr.Api.V3/openapi.json
    // https://raw.githubusercontent.com/Sonarr/Sonarr/v4.0.20.3014/src/Sonarr.Api.V3/openapi.json
    // Radarr's unfiltered moviefile request returned 400 in the reference run.
    use super::*;
    use axum::{
        Router,
        http::{HeaderMap, Method, StatusCode, Uri},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::net::TcpListener;

    const KEY: &str = "synthetic-fixture";

    async fn manager(steps: &[(&'static str, &'static str)]) -> (String, Arc<AtomicUsize>) {
        let steps = steps.to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let app = Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
            let step = steps.get(count.fetch_add(1, Ordering::SeqCst)).copied();
            async move {
                if method == Method::GET
                    && headers.get("x-api-key").is_some_and(|h| h == KEY)
                    && let Some((path, body)) = step
                    && uri == path
                {
                    return Ok(body);
                }
                Err(StatusCode::BAD_REQUEST)
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (origin, calls)
    }

    #[tokio::test]
    async fn radarr_uses_inline_files_and_only_requests_missing_files_by_movie_id() {
        const MOVIES: &str = r#"[{"id":1,"hasFile":true,"movieFile":{"id":40}},{"id":2,"hasFile":false},{"id":3,"movieFileId":41},{"id":4,"hasFile":true,"movieFile":null}]"#;
        let (origin, calls) = manager(&[
            ("/prefix/api/v3/movie", MOVIES),
            (
                "/prefix/api/v3/moviefile?movieId=3",
                r#"[{"id":41,"movieId":3}]"#,
            ),
            (
                "/prefix/api/v3/moviefile?movieId=4",
                r#"[{"id":42,"movieId":4}]"#,
            ),
        ])
        .await;
        let Snapshot::Radarr { movies, files } =
            fetch(&format!("{origin}/prefix/"), KEY, Service::Radarr)
                .await
                .unwrap()
        else {
            panic!()
        };
        assert_eq!(movies, MOVIES.as_bytes());
        assert_eq!(files, br#"[{"id":41,"movieId":3},{"id":42,"movieId":4}]"#);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn sonarr_combines_lists_without_rewriting_records_or_refetching_a_series() {
        const SERIES: &str = r#"[{"id":1},{"id":1},{"id":7}]"#;
        let (origin, calls) = manager(&[
            ("/api/v3/series", SERIES),
            (
                "/api/v3/episode?seriesId=1",
                r#"[{"seriesId":1,"id":2,"extra":1e4}]"#,
            ),
            ("/api/v3/episodefile?seriesId=1", " [ ] "),
            (
                "/api/v3/episode?seriesId=7",
                r#"[{"seriesId":7,"id":3},{"seriesId":7,"id":4}]"#,
            ),
            (
                "/api/v3/episodefile?seriesId=7",
                r#"[{"seriesId":7,"id":5}]"#,
            ),
        ])
        .await;
        let Snapshot::Sonarr {
            series,
            episodes,
            files,
        } = fetch(&origin, KEY, Service::Sonarr).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(series, SERIES.as_bytes());
        assert_eq!(
            episodes,
            br#"[{"seriesId":1,"id":2,"extra":1e4},{"seriesId":7,"id":3},{"seriesId":7,"id":4}]"#
        );
        assert_eq!(files, br#"[{"seriesId":7,"id":5}]"#);
        assert_eq!(calls.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn configuration_rejects_ambiguous_origins_public_ips_and_header_injection() {
        for origin in [
            "http://radarr:7878",
            "http://sonarr:8989/base/tv/",
            "http://10.2.3.4",
            "http://[fd00::7]:8989",
        ] {
            assert!(validate(origin, KEY).is_ok());
        }
        for origin in [
            "https://radarr",
            "http:///radarr",
            "http://radarr:0",
            "http://@radarr",
            "http://user:pass@radarr",
            "http://radarr/path?query",
            "http://radarr/#fragment",
            "http://radarr/path/../other",
            "http://radarr/%2e%2e/other",
            "http://radarr\\other",
            "http://192.0.2.42",
            "http://169.254.169.254",
            "http://[2001:db8::1]",
            "http://[::ffff:192.0.2.42]",
        ] {
            assert!(validate(origin, KEY).is_err());
        }
        for key in ["", " ", "two words", "a\r\nInjected: b"] {
            assert!(validate("http://radarr", key).is_err());
        }
    }

    #[tokio::test]
    async fn malformed_rows_invalid_ids_and_truncated_lists_fail_before_follow_up() {
        for rows in [
            "[",
            "{}",
            "[null]",
            "[[1]]",
            r#"[{"id":0}]"#,
            r#"[{"id":-1}]"#,
            r#"[{"id":1},{"id":2.5}]"#,
        ] {
            let (origin, calls) = manager(&[("/api/v3/series", rows)]).await;
            assert!(fetch(&origin, KEY, Service::Sonarr).await.is_err());
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn a_wrong_owner_or_a_missing_http_response_cancels_the_whole_snapshot() {
        let (origin, calls) = manager(&[
            ("/api/v3/series", r#"[{"id":1}]"#),
            ("/api/v3/episode?seriesId=1", r#"[{"seriesId":2,"id":2}]"#),
        ])
        .await;
        assert!(fetch(&origin, KEY, Service::Sonarr).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let (origin, calls) = manager(&[("/api/v3/movie", r#"[{"id":7,"hasFile":true}]"#)]).await;
        let error = fetch(&origin, KEY, Service::Radarr).await.err().unwrap();
        assert_eq!(format!("{error:?}"), "Error");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn budget_is_shared_across_responses() {
        const STEPS: &[(&str, &str)] = &[
            ("/api/v3/series", r#"[{"id":7}]"#),
            ("/api/v3/episode?seriesId=7", "[]"),
            ("/api/v3/episodefile?seriesId=7", "[]"),
        ];
        let (origin, calls) = manager(STEPS).await;
        assert!(
            fetch_limited(&origin, KEY, Service::Sonarr, 13)
                .await
                .is_err()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let (origin, _) = manager(STEPS).await;
        assert!(
            fetch_limited(&origin, KEY, Service::Sonarr, 14)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn radarr_needs_no_separate_file_call_for_a_complete_inline_response() {
        let (origin, calls) = manager(&[(
            "/api/v3/movie",
            r#"[{"id":7,"movieFileId":1,"movieFile":{"id":1}}]"#,
        )])
        .await;
        let Snapshot::Radarr { files, .. } = fetch(&origin, KEY, Service::Radarr).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(files, b"[]");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_complete_json_value_cannot_hide_a_partial_http_response() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        for header in [
            "Content-Length: 9",
            "Content-Range: bytes 0-1/9\r\nContent-Length: 2",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                while stream.read_line(&mut line).await.unwrap() > 0 && line != "\r\n" {
                    line.clear();
                }
                let response =
                    format!("HTTP/1.1 200 OK\r\n{header}\r\nConnection: close\r\n\r\n[]");
                stream
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            });
            let result = fetch(&origin, KEY, Service::Radarr).await;
            server.await.unwrap();
            assert!(result.is_err());
        }
    }

    #[tokio::test]
    async fn a_redirect_cannot_forward_the_credential() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let app = Router::new().fallback(move || {
            count.fetch_add(1, Ordering::SeqCst);
            async { axum::response::Redirect::temporary("/elsewhere") }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        assert!(fetch(&origin, KEY, Service::Radarr).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
