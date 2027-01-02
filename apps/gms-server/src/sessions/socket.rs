// SPDX-License-Identifier: AGPL-3.0-or-later

//! One bounded command channel per connected API login. No credentials enter
//! the registry. A reconnect drops the previous sender and its queued work.

use super::{command_input::Command, current};
use crate::ApiResult;
use axum::{
    Extension,
    body::Body,
    extract::{Request, State},
    http::StatusCode,
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use gms_store::{
    session_control,
    sessions::{Session, SessionError},
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep_until, timeout},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::server::create_response_with_body,
        protocol::{Role, WebSocketConfig},
    },
};
use uuid::Uuid;

const GRACE: Duration = Duration::from_secs(90);
const IO_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct Delivery {
    pub(super) actor: Session,
    pub(super) command: Command,
}

impl Delivery {
    pub(super) async fn authorized(
        &self,
        pool: &PgPool,
        target: Uuid,
    ) -> Result<bool, SessionError> {
        session_control::authorize_media(pool, &self.actor, target, &self.command.media).await
    }
}

#[derive(Clone, Default)]
pub(super) struct Connections(Arc<Mutex<HashMap<Uuid, mpsc::Sender<Delivery>>>>);

impl Connections {
    pub(super) fn contains(&self, id: Uuid) -> bool {
        self.0
            .lock()
            .is_ok_and(|map| map.get(&id).is_some_and(|s| !s.is_closed()))
    }

    pub(super) fn dispatch(&self, target: Uuid, delivery: Delivery) -> ApiResult<()> {
        let map = self.0.lock().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        // The reference also accepts commands for signed-in, offline players.
        // Never replay those commands when a device later reconnects.
        if let Some(sender) = map.get(&target) {
            sender
                .try_send(delivery)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        }
        Ok(())
    }

    fn register(&self, id: Uuid) -> Option<Registration> {
        let (sender, inbox) = mpsc::channel(16);
        let current = sender.downgrade();
        self.0.lock().ok()?.insert(id, sender);
        Some(Registration {
            registry: self.clone(),
            id,
            current,
            inbox,
        })
    }
}

struct Registration {
    registry: Connections,
    id: Uuid,
    current: mpsc::WeakSender<Delivery>,
    inbox: mpsc::Receiver<Delivery>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(sender) = self.current.upgrade()
            && let Ok(mut map) = self.registry.0.lock()
            && map.get(&self.id).is_some_and(|s| s.same_channel(&sender))
        {
            map.remove(&self.id);
        }
    }
}

pub(super) async fn upgrade(
    State(pool): State<PgPool>,
    Extension(sockets): Extension<Connections>,
    mut request: Request,
) -> ApiResult<Response> {
    let actor = current(&pool, request.headers()).await?;
    let response =
        create_response_with_body(&request, Body::empty).map_err(|_| StatusCode::BAD_REQUEST)?;
    let upgrade = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        if let Ok(Ok(stream)) = timeout(IO_TIMEOUT, upgrade).await {
            serve(pool, sockets, actor, stream).await;
        }
    });
    Ok(response)
}

fn event(kind: &str, data: Option<Value>) -> Message {
    let mut body = json!({"MessageType":kind,"MessageId":Uuid::new_v4().as_simple()});
    if let Some(data) = data {
        body["Data"] = data;
    }
    Message::Text(body.to_string().into())
}

#[derive(Deserialize)]
struct Inbound {
    #[serde(rename = "MessageType", alias = "messageType")]
    kind: String,
}

async fn serve(
    pool: PgPool,
    sockets: Connections,
    actor: Session,
    stream: hyper::upgrade::Upgraded,
) {
    let config = WebSocketConfig::default()
        .read_buffer_size(4096)
        .write_buffer_size(4096)
        .max_write_buffer_size(128 * 1024)
        .max_message_size(Some(16 * 1024))
        .max_frame_size(Some(16 * 1024));
    let mut ws =
        WebSocketStream::from_raw_socket(TokioIo::new(stream), Role::Server, Some(config)).await;
    let Some(mut channel) = sockets.register(actor.id) else {
        return;
    };
    let hello = event("ForceKeepAlive", Some(60.into()));
    if !matches!(timeout(IO_TIMEOUT, ws.send(hello)).await, Ok(Ok(()))) {
        return;
    }
    let mut deadline = Instant::now() + GRACE;
    loop {
        let frame = tokio::select! {
            biased;
            ()=sleep_until(deadline)=>break,
            delivery=channel.inbox.recv()=>{
                let Some(delivery)=delivery else {break};
                // A logout, demotion or replacement can race an enqueued message.
                if !matches!(delivery.authorized(&pool,actor.id).await,Ok(true)){
                    continue;
                }
                let command = delivery.command;
                event(command.kind,Some(command.data))
            }
            incoming=ws.next()=>{
                match incoming {
                    Some(Ok(Message::Text(data))) => {
                        let Ok(message)=serde_json::from_str::<Inbound>(&data) else {break};
                        if message.kind!="KeepAlive"{continue}
                        if !matches!(session_control::connected(&pool,&actor).await,Ok(true)){break}
                        deadline=Instant::now()+GRACE;
                        event("KeepAlive",None)
                    }
                    Some(Ok(Message::Ping(_)))=>{
                        // Tungstenite queues the automatic pong when reading a ping.
                        if !matches!(timeout(IO_TIMEOUT,ws.flush()).await,Ok(Ok(()))) {break}
                        continue;
                    }
                    Some(Ok(Message::Pong(_)))=>continue,
                    _=>break,
                }
            }
        };
        if channel.current.upgrade().is_none()
            || !matches!(timeout(IO_TIMEOUT, ws.send(frame)).await, Ok(Ok(())))
        {
            break;
        }
    }
    drop(channel);
    let _ = timeout(IO_TIMEOUT, ws.close(None)).await;
}
