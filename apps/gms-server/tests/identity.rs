// SPDX-License-Identifier: AGPL-3.0-or-later

//! #3 T1–T3. Local GMS process tests for the identity and access rules behind
//! the Jellyfin 12.4.0 operations listed in contracts/jellyfin.tsv.

use gms_store::{accounts, sessions};
use serde_json::{Value, json};
use sqlx::{ConnectOptions, PgPool};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    process::{Child, Command, Stdio},
    sync::{Barrier, mpsc},
    thread,
    time::Duration,
};
use tokio::task::spawn_blocking;
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(15);
const CLIENT: &str =
    r#"MediaBrowser Client="Identity", Device="Tablet", DeviceId="sample", Version="1.0""#;

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn configuration_probe_requires_an_active_session_and_exposes_only_supported_fields(
    pool: PgPool,
) {
    let server = Server::start(&pool).await;
    let get = |auth| server.request("GET", "/System/Configuration", auth, None);
    assert_eq!(get(None).status, 401);
    assert_eq!(get(Some(r#"MediaBrowser Token="invalid""#)).status, 401);
    let owner = accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    accounts::create_user(&pool, owner, "Lee", "fixture".into())
        .await
        .unwrap();
    let viewer = server.login("Lee");
    let info = get(Some(&viewer.auth)).json();
    assert_eq!(info["ServerName"], "Géhri Media Server");
    assert_eq!(info["QuickConnectAvailable"], true);
    assert_eq!(info["UICulture"], "en-US");
    assert_eq!(info["MetadataCountryCode"], "US");
    assert_eq!(info["PreferredMetadataLanguage"], "en");
    assert_eq!(info["IsStartupWizardCompleted"], false);
    assert!(info.get("MetadataPath").is_none());
    assert!(info.get("AccessToken").is_none());
    assert_eq!(
        server
            .request("POST", "/Sessions/Logout", Some(&viewer.auth), None)
            .status,
        204
    );
    assert_eq!(get(Some(&viewer.auth)).status, 401);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn server_uses_configured_origin_for_activation_instead_of_the_socket(pool: PgPool) {
    let server = Server::start(&pool).await;
    let owner = accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let user = accounts::create_user(&pool, owner, "Lee", "fixture".into())
        .await
        .unwrap();
    let admin = server.login("Robin");
    let request = server.request(
        "POST",
        &format!("/Admin/Users/{user}/Activation"),
        Some(&admin.auth),
        None,
    );
    assert_eq!(request.status, 200);
    assert!(
        request
            .body
            .contains(r#"href="https://media.example.test/activate/"#)
    );
    assert!(!request.body.contains("127.0.0.1"));
}

struct Server {
    child: Child,
    address: SocketAddr,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Response {
    status: u16,
    body: String,
}

impl Response {
    fn json(self) -> Value {
        assert_eq!(self.status, 200);
        serde_json::from_str(&self.body).expect("expected a JSON response")
    }
}

fn id(value: &Value) -> Uuid {
    Uuid::parse_str(value.as_str().expect("missing ID")).expect("invalid ID")
}

struct Login {
    auth: String,
    user: Uuid,
    session: Uuid,
}

impl Server {
    async fn start(pool: &PgPool) -> Self {
        Self::with_key(pool, None).await
    }

    async fn with_key(pool: &PgPool, key: Option<&std::path::Path>) -> Self {
        let key = key.map(std::path::Path::to_path_buf);
        // The ambient DATABASE_URL points to the maintenance database.
        // Pass only the generated database of this #[sqlx::test] to the child.
        let options = pool.connect_options();
        let database = options.get_database().expect("missing test database");
        let url = options.to_url_lossy();
        assert!(
            database.starts_with("_sqlx_test_") && url.path().strip_prefix('/') == Some(database)
        );
        spawn_blocking(move || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_gms-server"));
            command.env_remove("GMS_KEY_FILE");
            if let Some(path) = key {
                command.env("GMS_KEY_FILE", path);
            }
            let child = command
                .env("DATABASE_URL", url.as_str())
                .env("GMS_LISTEN", "127.0.0.1:0")
                .env("GMS_PUBLIC_ORIGIN", "https://media.example.test")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("could not launch gms-server");
            let mut server = Server {
                child,
                address: SocketAddr::from(([127, 0, 0, 1], 0)),
            };
            let stderr = server.child.stderr.take().unwrap();
            let (send, receive) = mpsc::channel();
            // Discard all diagnostics. Only the bound loopback address crosses
            // this channel, including on startup errors.
            thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if let Some(addr) = line
                        .strip_prefix("gms-server listening on ")
                        .and_then(|s| s.parse::<SocketAddr>().ok())
                    {
                        let _ = send.send(addr);
                        break;
                    }
                }
            });
            let address = receive
                .recv_timeout(TIMEOUT)
                .expect("server did not announce readiness");
            assert!(address.ip().is_loopback() && address.port() != 0);
            server.address = address;
            server
        })
        .await
        .unwrap()
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        auth: Option<&str>,
        body: Option<Value>,
    ) -> Response {
        let mut stream = TcpStream::connect_timeout(&self.address, TIMEOUT).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TIMEOUT)).unwrap();
        let auth = auth
            .map(|value| format!("Authorization: {value}\r\n"))
            .unwrap_or_default();
        let body = body.map(|v| v.to_string()).unwrap_or_default();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\
             {auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.address,
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut reply = String::new();
        stream.take(1024 * 1024).read_to_string(&mut reply).unwrap();
        let (headers, body) = reply.split_once("\r\n\r\n").expect("missing HTTP response");
        let status = headers
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        Response {
            status,
            body: body.to_owned(),
        }
    }

    fn authenticate(&self, name: &str) -> Response {
        self.request(
            "POST",
            "/Users/AuthenticateByName",
            Some(CLIENT),
            Some(json!({"Username":name, "Pw":"fixture"})),
        )
    }

    fn login(&self, name: &str) -> Login {
        let data = self.authenticate(name).json();
        let token = data["AccessToken"].as_str().expect("missing token");
        assert!(!token.is_empty());
        Login {
            auth: format!(r#"{CLIENT}, Token="{token}""#),
            user: id(&data["User"]["Id"]),
            session: id(&data["SessionInfo"]["Id"]),
        }
    }

    fn profile(&self, login: &Login) -> Value {
        let profile = self
            .request("GET", "/Users/Me", Some(&login.auth), None)
            .json();
        assert_eq!(id(&profile["Id"]), login.user);
        profile
    }

    fn assert_library(&self, login: &Login, library: Uuid) {
        let views = self
            .request("GET", "/UserViews", Some(&login.auth), None)
            .json();
        assert_eq!(views["TotalRecordCount"], 1);
        assert_eq!(views["Items"].as_array().unwrap().len(), 1);
        assert_eq!(id(&views["Items"][0]["Id"]), library);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn racing_the_first_setup_allows_only_the_winner_to_sign_in(pool: PgPool) {
    let server = Server::start(&pool).await;
    spawn_blocking(move || {
        let info = server
            .request("GET", "/System/Info/Public", None, None)
            .json();
        assert_eq!(info["StartupWizardCompleted"], false);
        let gate = Barrier::new(2);
        let claim = |name| {
            gate.wait();
            server
                .request(
                    "POST",
                    "/Startup/User",
                    None,
                    Some(json!({"Name":name, "Password":"fixture"})),
                )
                .status
        };
        let results = thread::scope(|scope| {
            let first = scope.spawn(|| claim("Alex"));
            let second = claim("Lee");
            [first.join().unwrap(), second]
        });
        let (winner, loser) = match results {
            [204, 401] => ("Alex", "Lee"),
            [401, 204] => ("Lee", "Alex"),
            _ => panic!("expected one setup winner, got {results:?}"),
        };
        assert_eq!(
            server
                .request("POST", "/Startup/Complete", None, None)
                .status,
            204
        );
        let profile = server.profile(&server.login(winner));
        assert_eq!(profile["Name"], winner);
        assert_eq!(profile["Policy"]["IsAdministrator"], true);
        assert_eq!(server.authenticate(loser).status, 401);
    })
    .await
    .unwrap();
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn second_owner_is_rejected_after_process_restart(pool: PgPool) {
    let first = Server::start(&pool).await;
    let claim = |server: &Server, name: &str| {
        server
            .request(
                "POST",
                "/Startup/User",
                None,
                Some(json!({"Name":name,"Password":"fixture"})),
            )
            .status
    };
    assert_eq!(claim(&first, "Robin"), 204);
    assert_eq!(
        first
            .request("POST", "/Startup/Complete", None, None)
            .status,
        204
    );
    let owner = first.login("Robin");
    drop(first);
    let restarted = Server::start(&pool).await;
    assert_eq!(claim(&restarted, "Alex"), 401);
    assert_eq!(restarted.authenticate("Alex").status, 401);
    assert_eq!(restarted.login("Robin").user, owner.user);
    let accounts: Vec<(Uuid, String)> = sqlx::query_as("SELECT id,role FROM users")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(accounts, [(owner.user, "admin".to_owned())]);
}

async fn owner(pool: &PgPool) -> Uuid {
    let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
        .await
        .unwrap();
    gms_store::startup::finish(pool, None).await.unwrap();
    admin
}

async fn viewer(pool: &PgPool, admin: Uuid, name: &str, kind: &str) -> (Uuid, Uuid) {
    let user = accounts::create_user(pool, admin, name, "fixture".into())
        .await
        .unwrap();
    let library =
        sqlx::query_scalar("INSERT INTO libraries(kind,name) VALUES ($1,$1) RETURNING id")
            .bind(kind)
            .fetch_one(pool)
            .await
            .unwrap();
    accounts::set_grant(pool, admin, user, library, true)
        .await
        .unwrap();
    (user, library)
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn restarting_preserves_server_accounts_sessions_and_separate_grants(pool: PgPool) {
    let server = Server::start(&pool).await;
    let admin = owner(&pool).await;
    let movies = viewer(&pool, admin, "Alex", "movies").await;
    let shows = viewer(&pool, admin, "Lee", "shows").await;
    assert_ne!(movies.0, shows.0);
    assert_ne!(movies.1, shows.1);
    let (server_id, profiles) = spawn_blocking(move || {
        let public = server
            .request("GET", "/System/Info/Public", None, None)
            .json();
        let server_id = id(&public["Id"]);
        assert_eq!(public["LocalAddress"], format!("http://{}", server.address));
        assert_eq!(public["OperatingSystem"], "");
        let profiles = [("Alex", movies), ("Lee", shows)].map(|(name, (user, library))| {
            let login = server.login(name);
            let profile = server.profile(&login);
            assert_eq!(login.user, user);
            assert_eq!(profile["Name"], name);
            assert_eq!(id(&profile["ServerId"]), server_id);
            assert_eq!(profile["Policy"]["IsAdministrator"], false);
            assert_eq!(
                profile["Policy"]["EnabledFolders"],
                json!([library.simple().to_string()])
            );
            server.assert_library(&login, library);
            (login, profile, library)
        });
        drop(server);
        (server_id, profiles)
    })
    .await
    .unwrap();
    let restarted = Server::start(&pool).await;
    spawn_blocking(move || {
        let public = restarted
            .request("GET", "/System/Info/Public", None, None)
            .json();
        assert_eq!(id(&public["Id"]), server_id);
        assert_eq!(public["StartupWizardCompleted"], true);
        for (login, profile, library) in profiles {
            assert!(
                restarted.profile(&login) == profile,
                "profile changed after restart"
            );
            restarted.assert_library(&login, library);
            let fresh = restarted.login(profile["Name"].as_str().unwrap());
            assert_ne!(fresh.session, login.session);
            assert_eq!(fresh.user, login.user);
            assert_eq!(restarted.profile(&fresh)["Policy"], profile["Policy"]);
            restarted.assert_library(&fresh, library);
        }
    })
    .await
    .unwrap();
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn denied_self_promotion_keeps_the_role_until_and_after_revocation(pool: PgPool) {
    let server = Server::start(&pool).await;
    let admin = owner(&pool).await;
    let user = accounts::create_user(&pool, admin, "Alex", "fixture".into())
        .await
        .unwrap();
    let (server, login) = spawn_blocking(move || {
        let login = server.login("Alex");
        assert_eq!(login.user, user);
        assert_eq!(server.profile(&login)["Policy"]["IsAdministrator"], false);
        let path = format!("/Users/{}/Policy", user.simple());
        let denied = server.request(
            "POST",
            &path,
            Some(&login.auth),
            Some(json!({"IsAdministrator":true})),
        );
        assert_eq!(denied.status, 403);
        assert_eq!(server.profile(&login)["Policy"]["IsAdministrator"], false);
        (server, login)
    })
    .await
    .unwrap();
    sessions::revoke(&pool, admin, login.session).await.unwrap();
    spawn_blocking(move || {
        assert_eq!(
            server
                .request("GET", "/Users/Me", Some(&login.auth), None)
                .status,
            401
        );
        assert_eq!(
            server.profile(&server.login("Alex"))["Policy"]["IsAdministrator"],
            false
        );
    })
    .await
    .unwrap();
}

// Radarr 7.1.2.11103 and Sonarr 4.0.20.3014 both send these headers
// on GET /System/Configuration. See contracts/arr.md.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn api_key_configuration_probe_survives_restart_but_fails_after_revocation(pool: PgPool) {
    let directory = tempfile::tempdir().unwrap();
    let master = directory.path().join("master");
    std::fs::write(&master, [42; 32]).unwrap();
    let server = Server::with_key(&pool, Some(&master)).await;
    accounts::setup_admin(&pool, "Robin", "fixture".into())
        .await
        .unwrap();
    let admin = server.login("Robin");
    let keys = |server: &Server| {
        server
            .request("GET", "/Auth/Keys", Some(&admin.auth), None)
            .json()
    };
    assert_eq!(
        server
            .request("POST", "/Auth/Keys?app=isolated", Some(&admin.auth), None)
            .status,
        204
    );
    let list = keys(&server);
    assert_eq!(list["TotalRecordCount"], 1);
    let token = list["Items"][0]["AccessToken"]
        .as_str()
        .expect("missing API key");
    assert_eq!(token.len(), 32);
    let auth = format!(r#"MediaBrowser Token="{token}""#);
    let paired = format!("{auth}\r\nX-MediaBrowser-Token: {token}");
    let configuration = |server: &Server, header: &str| {
        server.request("GET", "/System/Configuration", Some(header), None)
    };
    assert_eq!(
        configuration(&server, &paired).json()["QuickConnectAvailable"],
        true
    );
    let conflicting = format!("{auth}\r\nX-MediaBrowser-Token: unrelated");
    assert_eq!(configuration(&server, &conflicting).status, 401);
    assert_eq!(
        server.request("GET", "/Users/Me", Some(&auth), None).status,
        401
    );
    assert_eq!(
        server
            .request("GET", "/Auth/Keys", Some(&auth), None)
            .status,
        401
    );
    drop(server);
    let next = Server::with_key(&pool, Some(&master)).await;
    assert_eq!(configuration(&next, &paired).status, 200);
    assert_eq!(
        next.request(
            "DELETE",
            &format!("/Auth/Keys/{token}"),
            Some(&admin.auth),
            None
        )
        .status,
        204
    );
    assert_eq!(configuration(&next, &paired).status, 401);
    assert_eq!(keys(&next)["TotalRecordCount"], 0);
}
