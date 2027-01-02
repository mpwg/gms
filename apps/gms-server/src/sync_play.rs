// SPDX-License-Identifier: AGPL-3.0-or-later

//! SyncPlay groups live in one server process. A membership identifies a
//! login, even when two devices in the same group share an account.

use crate::{
    ApiResult, admin,
    sessions::{self, Connections},
    validation,
};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequestParts, Path, rejection::BytesRejection},
    http::{HeaderMap, StatusCode, request::Parts},
    middleware::map_response,
    response::Result as HttpResult,
    routing::{get, post},
};
use chrono::{SecondsFormat, Utc};
use gms_store::{
    policy::SyncPlayAccess,
    sessions::Session,
    sync_play::{self, Participant},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tokio::sync::{Mutex, MutexGuard};
use uuid::Uuid;

const MAX_GROUPS: usize = 128;
const MAX_MEMBERS: usize = 64;

pub(crate) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/SyncPlay/New", post(create))
        .route("/SyncPlay/Join", post(join))
        .route("/SyncPlay/Leave", post(leave))
        .route("/SyncPlay/List", get(list))
        .route("/SyncPlay/{id}", get(details))
        .route_layer(DefaultBodyLimit::max(16 * 1024))
        .layer(Extension(Groups::default()))
        .route_layer(map_response(admin::no_store))
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)
}

pub(crate) struct Update {
    pub(crate) kind: &'static str,
    pub(crate) data: Value,
}

impl Update {
    fn group(id: Uuid, kind: &str, data: Value) -> Self {
        Self {
            kind: "SyncPlayGroupUpdate",
            data: json!({"GroupId":id.as_simple(),"Type":kind,"Data":data}),
        }
    }

    fn stopped(id: Uuid) -> Self {
        Self {
            kind: "SyncPlayCommand",
            data: json!({
                "GroupId":id.as_simple(), "PlaylistItemId":Uuid::nil().as_simple(), "Command":"Stop",
                "PositionTicks":0, "When":now(), "EmittedAt":now()
            }),
        }
    }

    pub(crate) async fn visible(&self, pool: &PgPool, actor: &Session) -> bool {
        sync_play::participants(pool, &[actor.id], &[])
            .await
            .is_ok_and(|rows| rows.iter().any(|row| row.user_id == actor.user_id))
    }
}

#[derive(Clone, Default)]
struct Groups(Arc<Mutex<Vec<Group>>>);

struct Group {
    id: Uuid,
    name: String,
    members: Vec<Uuid>,
}

type Accounts = HashMap<Uuid, Participant>;

impl Group {
    fn describe(&self, live: &Accounts) -> Value {
        let mut seen = HashSet::new();
        let participants: Vec<_> = self
            .members
            .iter()
            .filter_map(|id| live.get(id))
            .filter(|user| seen.insert(user.user_id))
            .map(|user| &user.username)
            .collect();
        json!({"GroupId":self.id.as_simple(), "GroupName":self.name, "State":"Idle",
               "Participants":participants,"LastUpdatedAt":now()})
    }

    fn add(&mut self, client: &Client, live: &Accounts) -> Value {
        let id = client.actor.id;
        self.members.retain(|member| *member != id);
        client.sockets.sync(
            &self.members,
            Update::group(self.id, "UserJoined", json!(live[&id].username)),
        );
        self.members.push(id);
        let info = self.describe(live);
        client
            .sockets
            .sync(&[id], Update::group(self.id, "GroupJoined", info.clone()));
        client.sockets.sync(&[id], Update::stopped(self.id));
        info
    }
}

struct Client {
    actor: Session,
    pool: PgPool,
    groups: Groups,
    sockets: Connections,
}

impl FromRequestParts<PgPool> for Client {
    type Rejection = StatusCode;
    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> ApiResult<Self> {
        let actor = sessions::current(pool, &parts.headers).await?;
        let Extension(groups) = Extension::<Groups>::from_request_parts(parts, pool)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let Extension(sockets) = Extension::<Connections>::from_request_parts(parts, pool)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(Self {
            actor,
            groups,
            sockets,
            pool: pool.clone(),
        })
    }
}

struct Meeting<'a> {
    groups: MutexGuard<'a, Vec<Group>>,
    live: Accounts,
}

impl Client {
    // Serialize membership changes while refreshing the participating
    // logins in one PostgreSQL snapshot. Never wait here for client I/O.
    async fn current(&self) -> ApiResult<Meeting<'_>> {
        let mut groups = self.groups.0.lock().await;
        let mut ids = vec![self.actor.id];
        for group in groups.iter() {
            ids.extend_from_slice(&group.members);
        }
        let live: Accounts = sync_play::participants(&self.pool, &ids, &[])
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .into_iter()
            .map(|user| (user.id, user))
            .collect();
        groups.retain_mut(|group| {
            group.members.retain(|id| live.contains_key(id));
            !group.members.is_empty()
        });
        if !live
            .get(&self.actor.id)
            .is_some_and(|user| user.user_id == self.actor.user_id)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(Meeting { groups, live })
    }
}

impl Meeting<'_> {
    fn remove(&mut self, client: &Client) -> bool {
        let login = client.actor.id;
        let Some(index) = self.groups.iter().position(|g| g.members.contains(&login)) else {
            return false;
        };
        let group = &mut self.groups[index];
        group.members.retain(|id| *id != login);
        client.sockets.sync(
            &[login],
            Update::group(group.id, "GroupLeft", json!(group.id)),
        );
        client.sockets.sync(
            &group.members,
            Update::group(group.id, "UserLeft", json!(self.live[&login].username)),
        );
        if group.members.is_empty() {
            self.groups.remove(index);
        }
        true
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase")]
struct NewGroup {
    #[serde(alias = "groupName")]
    group_name: Option<Value>,
}

async fn create(
    client: Client,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<Json<Value>> {
    let request: NewGroup = validation::object(&headers, body, "requestData")?;
    let name = match request.group_name {
        None => String::new(),
        Some(Value::String(name))
            if name.encode_utf16().count() <= 200 && !name.contains(char::is_control) =>
        {
            name
        }
        Some(Value::Number(number)) => number.to_string(),
        _ => {
            return Err(validation::invalid(
                json!({"GroupName":["Expected a group name of up to 200 characters."]}),
            )
            .into());
        }
    };
    let mut meeting = client.current().await?;
    if meeting.live[&client.actor.id].access != SyncPlayAccess::CreateAndJoinGroups {
        return Err(StatusCode::FORBIDDEN.into());
    }
    if meeting.groups.len() >= MAX_GROUPS {
        return Err(StatusCode::SERVICE_UNAVAILABLE.into());
    }
    meeting.remove(&client);
    let mut group = Group {
        id: Uuid::new_v4(),
        name,
        members: Vec::new(),
    };
    let info = group.add(&client, &meeting.live);
    meeting.groups.push(group);
    Ok(Json(info))
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase")]
struct Join {
    #[serde(alias = "groupId")]
    group_id: Uuid,
}

async fn join(
    client: Client,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> HttpResult<StatusCode> {
    let Join { group_id } = validation::object(&headers, body, "requestData")?;
    let mut meeting = client.current().await?;
    let Some(group) = meeting.groups.iter().find(|g| g.id == group_id) else {
        client.sockets.sync(
            &[client.actor.id],
            Update::group(Uuid::nil(), "GroupDoesNotExist", json!("")),
        );
        return Ok(StatusCode::NO_CONTENT);
    };
    if !group.members.contains(&client.actor.id) {
        if group.members.len() >= MAX_MEMBERS {
            return Err(StatusCode::SERVICE_UNAVAILABLE.into());
        }
        meeting.remove(&client);
    }
    let group = meeting
        .groups
        .iter_mut()
        .find(|g| g.id == group_id)
        .ok_or(StatusCode::NOT_FOUND)?;
    group.add(&client, &meeting.live);
    Ok(StatusCode::NO_CONTENT)
}

async fn leave(client: Client) -> ApiResult<StatusCode> {
    if !client.current().await?.remove(&client) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list(client: Client) -> ApiResult<Json<Vec<Value>>> {
    let meeting = client.current().await?;
    Ok(Json(
        meeting
            .groups
            .iter()
            .map(|group| group.describe(&meeting.live))
            .collect(),
    ))
}

async fn details(client: Client, Path(id): Path<String>) -> HttpResult<Json<Value>> {
    let id = Uuid::parse_str(&id).map_err(|_| StatusCode::NOT_FOUND)?;
    let meeting = client.current().await?;
    let group = meeting
        .groups
        .iter()
        .find(|g| g.id == id)
        .ok_or_else(validation::not_found)?;
    Ok(Json(group.describe(&meeting.live)))
}
