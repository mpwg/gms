// SPDX-License-Identifier: AGPL-3.0-or-later

//! #86. Database secrets are mutually exclusive and never enter diagnostics.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

const URL: &str = "postgresql://test:private-value@localhost/fixture";

fn server(secret: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gms-server"));
    command.env_clear().env("DATABASE_URL_FILE", secret);
    command
}

fn fails(command: &mut Command, expected: &str) {
    let output = command.output().unwrap();
    assert!(!output.status.success());
    for data in [&output.stdout, &output.stderr] {
        let line = String::from_utf8_lossy(data);
        assert!(!line.contains("private-") && !line.contains("://"));
    }
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(expected),
        "expected {expected}"
    );
}

#[test]
fn configuring_both_sources_is_an_error_even_when_one_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("private-path");
    fs::write(&file, URL).unwrap();
    for direct in ["", URL] {
        fails(
            server(&file)
                .env("DATABASE_URL", direct)
                .env("GMS_LISTEN", "invalid"),
            "DATABASE_URL_FILE",
        );
    }
    fails(
        server(Path::new(""))
            .env("DATABASE_URL", URL)
            .env("GMS_LISTEN", "invalid"),
        "DATABASE_URL_FILE",
    );
}

#[test]
fn database_file_requires_a_single_bounded_postgres_url() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("private-path");
    // An invalid listen address stops the process after loading the URL and
    // before contacting any database, even if a malformed source is accepted.
    let check = |path: &Path, expected| fails(server(path).env("GMS_LISTEN", "invalid"), expected);
    check(&file, "DATABASE_URL_FILE");
    check(dir.path(), "DATABASE_URL_FILE");
    for data in [
        "",
        "\n",
        "postgresql://",
        "https://private-value",
        " private-value",
        &format!(" {URL}"),
        &format!("{URL} "),
        &format!("{URL}\r"),
        &format!("{URL}\n\n"),
        &format!("{URL}\r\n{URL}"),
        &format!("{URL}\0"),
        &format!("{URL}{}", "a".repeat(8192)),
    ] {
        fs::write(&file, data).unwrap();
        check(&file, "DATABASE_URL_FILE");
    }
    fs::write(&file, b"postgres://private-value/\xff").unwrap();
    check(&file, "DATABASE_URL_FILE");
    let full = format!("{URL}{}", "a".repeat(8192 - URL.len()));
    fs::write(&file, format!("{full}\n")).unwrap();
    check(&file, "DATABASE_URL_FILE");
    for data in [
        URL,
        &format!("{URL}\n"),
        &format!("{URL}\r\n"),
        "postgres://localhost/fixture",
        &full,
        &format!("{URL}?application_name=demo://"),
    ] {
        fs::write(&file, data).unwrap();
        check(&file, "GMS_LISTEN");
    }
}

#[test]
fn database_driver_errors_reveal_neither_url_nor_secret_path() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("private-path");
    // SQLx rejects an unknown TLS mode before opening a connection.
    fs::write(&file, format!("{URL}?sslmode=private-invalid")).unwrap();
    fails(&mut server(&file), "could not connect to PostgreSQL");
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn read_id(path: &Path) -> String {
    const TIMEOUT: Duration = Duration::from_secs(15);
    let mut child = Running(
        server(path)
            .env("GMS_LISTEN", "127.0.0.1:0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let diagnostics = child.0.stderr.take().unwrap();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        // Only the parsed listening address can reach a test diagnostic.
        for line in BufReader::new(diagnostics).lines().map_while(Result::ok) {
            if let Some(address) = line
                .strip_prefix("gms-server listening on ")
                .and_then(|s| s.parse::<SocketAddr>().ok())
            {
                let _ = send.send(address);
                break;
            }
        }
    });
    let address = receive.recv_timeout(TIMEOUT).expect("no listening address");
    assert!(address.ip().is_loopback() && address.port() != 0);
    let mut socket = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    socket.set_write_timeout(Some(TIMEOUT)).unwrap();
    write!(
        socket,
        "GET /System/Info/Public HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    socket
        .take(64 * 1024)
        .read_to_string(&mut response)
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 200 "));
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    let info: serde_json::Value = serde_json::from_str(body).unwrap();
    info["Id"].as_str().unwrap().to_owned()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn mounted_url_opens_the_isolated_database_and_serves_its_identity(pool: sqlx::PgPool) {
    let expected = gms_store::initialize(&pool).await.unwrap();
    // Keep socket and TLS options from the SQLx test cluster, replacing the
    // maintenance database with the database created for this test alone.
    let mut url = url::Url::parse(&std::env::var("DATABASE_URL").unwrap()).unwrap();
    let options = pool.connect_options();
    let database = options.get_database().unwrap();
    assert!(database.starts_with("_sqlx_test_"));
    url.set_path(database);
    let actual = tokio::task::spawn_blocking(move || {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, "{}\r", url.as_str()).unwrap();
        read_id(file.path())
    })
    .await
    .unwrap();
    assert_eq!(actual, expected.simple().to_string());
}
