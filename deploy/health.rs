// SPDX-License-Identifier: AGPL-3.0-or-later

//! One-shot probe for the two GMS scratch images.

use std::{
    env,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpStream},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::ExitCode,
    sync::mpsc,
    thread,
    time::Duration,
};

const LIMIT: usize = 8192;

#[derive(Clone, Copy)]
enum Service {
    Server,
    Worker,
}

fn exchange(service: Service, mut socket: impl Read + Write) -> io::Result<bool> {
    let (path, host) = match service {
        Service::Server => ("/System/Info/Public", "127.0.0.1:8096"),
        Service::Worker => ("/v1/health", "localhost"),
    };
    write!(
        socket,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )?;
    let mut reply = String::new();
    socket.take(LIMIT as u64 + 1).read_to_string(&mut reply)?;
    let Some((headers, body)) = reply.split_once("\r\n\r\n") else {
        return Ok(false);
    };
    // Only the fixed, length-delimited JSON responses emitted by GMS.
    let length = format!("Content-Length: {}", body.len());
    Ok(reply.len() <= LIMIT
        && headers.starts_with("HTTP/1.1 200 OK\r\n")
        && headers.lines().any(|h| h.eq_ignore_ascii_case(&length))
        && headers.lines().any(|h| {
            h.eq_ignore_ascii_case("Content-Type: application/json")
                || h.eq_ignore_ascii_case("Content-Type: application/json; charset=utf-8")
        })
        && match service {
            Service::Server => {
                body.starts_with('{')
                    && body.ends_with('}')
                    && body.contains(r#""ProductName":"Géhri Media Server""#)
            }
            Service::Worker => body == r#"{"component":"gms-transcoder","version":1}"#,
        })
}

// A single deadline covers connect (including Unix listen backlog), write
// and all reads. Exiting this one-shot process also releases a stalled socket.
fn bounded(timeout: Duration, probe: impl FnOnce() -> io::Result<bool> + Send + 'static) -> bool {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(probe().unwrap_or(false));
        })
        .is_ok()
        && rx.recv_timeout(timeout).unwrap_or(false)
}

fn probe() -> io::Result<bool> {
    let mut args = env::args_os().skip(1);
    let mode = args.next();
    match (mode.as_deref().and_then(|s| s.to_str()), args.next()) {
        (Some("server"), None) => exchange(
            Service::Server,
            TcpStream::connect((Ipv4Addr::LOCALHOST, 8096))?,
        ),
        (Some("worker"), None) => {
            let Some(path) = env::var_os("GMS_WORKER_SOCKET")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
            else {
                return Ok(false);
            };
            exchange(Service::Worker, UnixStream::connect(path)?)
        }
        _ => Ok(false),
    }
}

fn main() -> ExitCode {
    if bounded(Duration::from_secs(2), probe) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::Shutdown, os::unix::net::UnixStream};

    const SERVER: &str = r#"{"Id":"test","ProductName":"Géhri Media Server","Version":"12.4.0"}"#;
    const WORKER: &str = r#"{"component":"gms-transcoder","version":1}"#;

    fn response(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    fn fixture(service: Service, reply: &str) -> (bool, String) {
        let (client, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(reply.as_bytes()).unwrap();
        peer.shutdown(Shutdown::Write).unwrap();
        let accepted = exchange(service, client).unwrap();
        let mut sent = String::new();
        peer.read_to_string(&mut sent).unwrap();
        (accepted, sent)
    }

    #[test]
    fn each_service_receives_one_local_request_and_must_identify_itself() {
        for (service, path, body) in [
            (Service::Server, "/System/Info/Public", SERVER),
            (Service::Worker, "/v1/health", WORKER),
        ] {
            let (ok, sent) = fixture(service, &response(body));
            assert!(ok);
            assert!(sent.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
            assert!(sent.ends_with("Connection: close\r\n\r\n"));
        }
    }

    #[test]
    fn rejects_other_services_versions_redirects_and_incomplete_replies() {
        for body in [
            SERVER,
            "",
            "{}",
            r#"{"component":"gms-transcoder","version":10}"#,
        ] {
            assert!(!fixture(Service::Worker, &response(body)).0);
        }
        let full = response(SERVER);
        for bad in [
            response(WORKER),
            response(r#"{"ProductName":""}"#),
            response(r#"{"ServerName":"Géhri Media Server"}"#),
            full.replace("200 OK", "503 Service Unavailable"),
            full.replace("200 OK", "302 Found"),
            full.replace("application/json", "text/html"),
            full.replace("content-length: ", "content-length: 9"),
            full.trim_end_matches('}').to_owned(),
        ] {
            assert!(!fixture(Service::Server, &bad).0);
        }
    }

    #[test]
    fn oversized_bodies_are_never_accepted() {
        let body = format!(
            r#"{{"ServerName":"{}","ProductName":"Géhri Media Server"}}"#,
            "x".repeat(8192)
        );
        let (client, mut peer) = UnixStream::pair().unwrap();
        let writer = std::thread::spawn(move || {
            let _ = peer.write_all(response(&body).as_bytes());
            peer.shutdown(Shutdown::Write).ok();
            let _ = peer.read_to_end(&mut vec![]);
        });
        assert!(!exchange(Service::Server, client).unwrap_or(false));
        writer.join().unwrap();
    }

    #[test]
    fn a_valid_body_without_connection_close_exceeds_the_deadline() {
        let (client, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(response(WORKER).as_bytes()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let start = std::time::Instant::now();
        assert!(!bounded(Duration::from_millis(20), move || exchange(
            Service::Worker,
            client
        )));
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
