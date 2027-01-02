// SPDX-License-Identifier: AGPL-3.0-or-later

//! #91 T2/T3. HTTP and WebSocket behaviour observed with unmodified
//! Jellyfin 12.4.0 and synthetic MediaBrowser clients. Device binding and
//! invalidation of superseded sockets are additional GMS checks. A command
//! accepted while offline must never be replayed after a reconnect.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderValue, Request, StatusCode, header, request::Builder},
};
use futures_util::{SinkExt, StreamExt};
use gms_store::{
    accounts,
    sessions::{self, Client, Device, Login},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{net::SocketAddr, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream, client_async,
    tungstenite::{Error, Message, client::IntoClientRequest},
};
use tower::ServiceExt;
use uuid::Uuid;

const LIMIT: Duration = Duration::from_secs(5);
const KEEP_ALIVE: &str = r#"{"MessageType":"KeepAlive"}"#;
const REPORT: &str = concat!(
    "/Sessions/Capabilities?playableMediaTypes=Video,Audio",
    "&supportedCommands=DisplayMessage,SetVolume,PlayState,Select,GoHome",
    "&supportsMediaControl=true",
);

async fn login(pool: &PgPool, name: &str, id: &str) -> Login {
    sessions::authenticate(
        pool,
        name,
        "fixture".into(),
        Client {
            app_name: "GMS Fixture",
            app_version: "0.1.0",
            device: Device { id, name: "Suite" },
        },
    )
    .await
    .unwrap()
}

fn authorization(actor: &Login, device: &str) -> HeaderValue {
    let mut value = HeaderValue::from_str(&format!(
        r#"MediaBrowser Client="GMS Fixture", Device="Suite", DeviceId="{device}", Version="0.1.0", Token="{}""#,
        actor.token
    ))
    .unwrap();
    value.set_sensitive(true);
    value
}

struct Server {
    app: Router,
    address: SocketAddr,
    _tasks: JoinSet<()>,
    owner: Uuid,
}

impl Server {
    async fn start(pool: &PgPool) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let owner = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        accounts::create_user(pool, owner, "Lee", "fixture".into())
            .await
            .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let service = app.clone();
        let mut tasks = JoinSet::new();
        tasks.spawn(async move { axum::serve(listener, service).await.unwrap() });
        Self {
            app,
            address,
            _tasks: tasks,
            owner,
        }
    }

    async fn upgrade(&self, auth: Option<HeaderValue>) -> Result<Channel, Error> {
        let mut request = format!("ws://{}/socket", self.address)
            .into_client_request()
            .unwrap();
        if let Some(value) = auth {
            request.headers_mut().insert(header::AUTHORIZATION, value);
        }
        let tcp = TcpStream::connect(self.address).await.unwrap();
        let (socket, response) = timeout(LIMIT, client_async(request, tcp)).await.unwrap()?;
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        Ok(Channel(socket))
    }

    async fn connect(&self, actor: &Login) -> Channel {
        let auth = authorization(actor, &actor.session.external_id);
        let mut channel = match self.upgrade(Some(auth)).await {
            Ok(channel) => channel,
            Err(Error::Http(response)) => {
                panic!("expected 101 on /socket, got {}", response.status())
            }
            Err(_) => panic!("WebSocket handshake failed"),
        };
        channel
            .expect(json!({"MessageType":"ForceKeepAlive","Data":60}))
            .await;
        channel.keep_alive().await;
        channel
    }

    async fn reject_upgrade(&self, auth: Option<HeaderValue>) {
        let Err(Error::Http(response)) = self.upgrade(auth).await else {
            panic!("expected HTTP rejection of an unauthenticated WebSocket");
        };
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.body().as_ref().is_none_or(Vec::is_empty));
    }

    async fn request(&self, actor: &Login, request: Builder, expected: StatusCode) -> Value {
        let request = request
            .header(
                header::AUTHORIZATION,
                authorization(actor, &actor.session.external_id),
            )
            .body(Body::empty())
            .unwrap();
        let path = request.uri().path().to_owned();
        let response = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "{path}");
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
        match expected {
            StatusCode::OK => return serde_json::from_slice(&bytes).unwrap(),
            StatusCode::NO_CONTENT => assert!(bytes.is_empty()),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
                assert_eq!(parts.headers[header::CONTENT_TYPE], "text/plain");
                assert!(bytes.as_ref() == b"Error processing request.");
            }
            _ => unreachable!(),
        }
        Value::Null
    }

    async fn command(&self, actor: &Login, target: &Login, action: &str, expected: StatusCode) {
        let id = target.session.id.simple();
        self.request(
            actor,
            Request::post(format!("/Sessions/{id}/{action}")),
            expected,
        )
        .await;
    }

    async fn report(&self, target: &Login) {
        self.request(target, Request::post(REPORT), StatusCode::NO_CONTENT)
            .await;
    }
}

struct Channel(WebSocketStream<TcpStream>);

impl Channel {
    async fn expect(&mut self, expected: Value) {
        let kind = &expected["MessageType"];
        let Ok(Some(Ok(Message::Text(text)))) = timeout(LIMIT, self.0.next()).await else {
            panic!("expected a {kind} text frame");
        };
        let mut message: Value = serde_json::from_str(&text).unwrap();
        let id = message.as_object_mut().unwrap().remove("MessageId");
        let id = id
            .as_ref()
            .and_then(Value::as_str)
            .expect("missing MessageId");
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert!(message == expected, "unexpected {kind} envelope or data");
    }

    async fn expect_pause(&mut self, actor: &Login) {
        self.expect(json!({
            "MessageType":"Playstate",
            "Data":{"Command":"Pause","ControllingUserId":actor.session.user_id.simple()}
        }))
        .await;
    }

    // The next ordered reply must be KeepAlive. A stray command fails the
    // assertion without depending on an arbitrary period of silence.
    async fn keep_alive(&mut self) {
        self.0.send(Message::text(KEEP_ALIVE)).await.unwrap();
        self.expect(json!({"MessageType":"KeepAlive"})).await;
    }

    async fn expect_revoked(mut self) {
        // A server can close immediately or when it checks this heartbeat.
        let _ = self.0.send(Message::text(KEEP_ALIVE)).await;
        self.expect_closed().await;
    }

    async fn expect_closed(mut self) {
        assert!(
            matches!(
                timeout(LIMIT, self.0.next()).await.unwrap(),
                None | Some(Ok(Message::Close(_))) | Some(Err(Error::ConnectionClosed))
            ),
            "retired socket must close without delivering another message"
        );
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn websocket_upgrade_requires_a_login_for_the_presented_device(pool: PgPool) {
    let server = Server::start(&pool).await;
    let tv = login(&pool, "Lee", "tv").await;
    server.reject_upgrade(None).await;
    server
        .reject_upgrade(Some(authorization(&tv, "phone")))
        .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_the_selected_device_receives_authorized_commands(pool: PgPool) {
    let server = Server::start(&pool).await;
    let tv = login(&pool, "Lee", "tv").await;
    let phone = login(&pool, "Lee", "phone").await;
    let mut receiver = server.connect(&tv).await;
    let mut controller = server.connect(&phone).await;
    server.report(&tv).await;

    let user = phone.session.user_id.simple().to_string();
    let list = server
        .request(
            &phone,
            Request::get(format!("/Sessions?controllableByUserId={user}")),
            StatusCode::OK,
        )
        .await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert!(list[0]["Id"] == tv.session.id.simple().to_string());
    assert!(list[0]["SupportsRemoteControl"] == true);
    assert!(list[0]["SupportsMediaControl"] == true);

    server
        .command(&phone, &tv, "Playing/Pause", StatusCode::NO_CONTENT)
        .await;
    receiver.expect_pause(&phone).await;
    server
        .command(&phone, &tv, "Command/Select", StatusCode::NO_CONTENT)
        .await;
    receiver
        .expect(json!({
            "MessageType":"GeneralCommand",
            "Data":{"Name":"Select","Arguments":{},"ControllingUserId":user}
        }))
        .await;

    let admin = login(&pool, "Robin", "office").await;
    server
        .command(
            &admin,
            &tv,
            "Playing/Seek?seekPositionTicks=123400000",
            StatusCode::NO_CONTENT,
        )
        .await;
    receiver
        .expect(json!({
            "MessageType":"Playstate",
            "Data":{
                "Command":"Seek",
                "SeekPositionTicks":123400000,
                "ControllingUserId":server.owner.simple()
            }
        }))
        .await;
    receiver.keep_alive().await;
    controller.keep_alive().await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn another_regular_account_cannot_send_stop_to_either_device(pool: PgPool) {
    let server = Server::start(&pool).await;
    accounts::create_user(&pool, server.owner, "Alex", "fixture".into())
        .await
        .unwrap();
    let guest = login(&pool, "Alex", "office").await;
    let tv = login(&pool, "Lee", "tv").await;
    let phone = login(&pool, "Lee", "phone").await;
    let mut receiver = server.connect(&tv).await;
    let mut controller = server.connect(&phone).await;
    server.report(&tv).await;
    server
        .command(&guest, &tv, "Playing/Stop", StatusCode::FORBIDDEN)
        .await;
    receiver.keep_alive().await;
    controller.keep_alive().await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reconnecting_a_login_delivers_only_new_commands_to_the_latest_socket(pool: PgPool) {
    let server = Server::start(&pool).await;
    let tv = login(&pool, "Lee", "tv").await;
    let phone = login(&pool, "Lee", "phone").await;
    server.report(&tv).await;
    server
        .command(&phone, &tv, "Playing/Stop", StatusCode::NO_CONTENT)
        .await;

    // Both upgrades must start with ForceKeepAlive and answer the first
    // heartbeat, without replaying the Stop accepted while the TV was offline.
    let previous = server.connect(&tv).await;
    let mut current = server.connect(&tv).await;
    server
        .command(&phone, &tv, "Playing/Pause", StatusCode::NO_CONTENT)
        .await;
    previous.expect_closed().await;
    current.expect_pause(&phone).await;
    current.keep_alive().await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn replacement_and_logout_retire_the_exact_command_channel(pool: PgPool) {
    let server = Server::start(&pool).await;
    let phone = login(&pool, "Lee", "phone").await;
    let old = login(&pool, "Lee", "tv").await;
    let retired = server.connect(&old).await;
    server.report(&old).await;

    let current = login(&pool, "Lee", "tv").await;
    let mut receiver = server.connect(&current).await;
    server.report(&current).await;
    server
        .command(&phone, &old, "Playing/Stop", StatusCode::NOT_FOUND)
        .await;
    server
        .command(&phone, &current, "Playing/Pause", StatusCode::NO_CONTENT)
        .await;
    receiver.expect_pause(&phone).await;
    retired.expect_revoked().await;
    server.reject_upgrade(Some(authorization(&old, "tv"))).await;

    server
        .request(
            &current,
            Request::post("/Sessions/Logout"),
            StatusCode::NO_CONTENT,
        )
        .await;
    server
        .command(&phone, &current, "Playing/Stop", StatusCode::NOT_FOUND)
        .await;
    receiver.expect_revoked().await;
    server
        .reject_upgrade(Some(authorization(&current, "tv")))
        .await;
}
