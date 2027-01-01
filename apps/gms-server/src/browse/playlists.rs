// SPDX-License-Identifier: AGPL-3.0-or-later

//! Personal video playlists. An entry ID is the media ID, including repeats.

use axum::{
    Json, Router,
    extract::Path,
    http::{StatusCode, Uri},
    response::{IntoResponse, Response, Result as HttpResult},
    routing::{get, post},
};
use gms_store::playlists::{self, Changes, Edit, Error, Playlist, Share};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{Catalog, ItemPage, id};
use crate::validation;

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Playlists", post(create))
        .route("/Playlists/{playlistId}", get(details).post(update))
        .route(
            "/Playlists/{playlistId}/Items",
            get(items).post(add).delete(remove),
        )
        .route(
            "/Playlists/{playlistId}/Items/{itemId}/Move/{newIndex}",
            post(move_item),
        )
        .route("/Playlists/{playlistId}/Users", get(users))
        .route(
            "/Playlists/{playlistId}/Users/{userId}",
            get(user).post(set_user).delete(unshare),
        )
}

fn failure(error: Error) -> Response {
    match error {
        Error::Forbidden => StatusCode::FORBIDDEN.into_response(),
        Error::Missing => (StatusCode::NOT_FOUND, Json("Playlist not found")).into_response(),
        Error::Invalid => StatusCode::BAD_REQUEST.into_response(),
        Error::Database(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Permission {
    #[serde(alias = "userId")]
    user_id: Uuid,
    #[serde(alias = "canEdit", default)]
    can_edit: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Payload {
    #[serde(alias = "name")]
    name: Option<String>,
    #[serde(alias = "ids")]
    ids: Option<Vec<Uuid>>,
    #[serde(alias = "users")]
    users: Option<Vec<Permission>>,
    #[serde(alias = "isPublic")]
    is_public: Option<bool>,
    #[serde(alias = "userId")]
    user_id: Option<Uuid>,
    #[serde(alias = "mediaType")]
    media_type: Option<String>,
}

impl Payload {
    fn changes(self, actor: Uuid) -> Result<Changes, StatusCode> {
        if self.user_id.is_some_and(|user| user != actor) {
            return Err(StatusCode::FORBIDDEN);
        }
        if self.media_type.as_deref().is_some_and(|kind| {
            !kind.eq_ignore_ascii_case("video") && !kind.eq_ignore_ascii_case("unknown")
        }) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Changes {
            name: self.name,
            items: self.ids,
            public: self.is_public,
            shares: self.users.map(|rows| {
                rows.into_iter()
                    .map(|p| Share {
                        user_id: p.user_id,
                        can_edit: p.can_edit,
                    })
                    .collect()
            }),
        })
    }
}

fn query_ids(uri: &Uri, field: &str) -> Result<Vec<Uuid>, Response> {
    let mut ids = Vec::new();
    for (name, value) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if name.eq_ignore_ascii_case(field) {
            for token in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                ids.push(validation::path_id(field, token)?);
            }
        }
    }
    Ok(ids)
}

fn argument(uri: &Uri, field: &str) -> Option<String> {
    url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .find(|(name, _)| name.eq_ignore_ascii_case(field))
        .map(|(_, value)| value.into_owned())
}

fn number(field: &str, value: &str) -> Result<u32, Response> {
    value
        .parse()
        .map_err(|_| validation::invalid(json!({(field):validation::invalid_value(value)})))
}

async fn create(c: Catalog, uri: Uri, body: Option<Json<Payload>>) -> HttpResult<Json<Value>> {
    // Older clients put these fields in the URL. Catalog already
    // validated the query's userId against the current session.
    let json_body = body.is_some();
    let payload = match body {
        Some(Json(data)) => data,
        None => Payload {
            name: argument(&uri, "name"),
            ids: Some(query_ids(&uri, "ids")?),
            media_type: argument(&uri, "mediaType"),
            ..Payload::default()
        },
    };
    let changes = payload.changes(c.actor)?;
    if changes.name.is_none() {
        if json_body {
            return Err(validation::invalid(json!({"$":[
                "JSON deserialization for type 'Jellyfin.Api.Models.PlaylistDtos.CreatePlaylistDto' was missing required properties including: 'Name'."
            ]})).into());
        }
        return Err(validation::missing("Name", false).into());
    }
    let list = playlists::create(&c.pool, c.actor, changes)
        .await
        .map_err(failure)?;
    Ok(Json(json!({"Id":id(list)})))
}

async fn update(
    c: Catalog,
    Path(raw): Path<String>,
    Json(data): Json<Payload>,
) -> HttpResult<StatusCode> {
    let list = validation::path_id("playlistId", &raw)?;
    playlists::update(&c.pool, c.actor, list, data.changes(c.actor)?)
        .await
        .map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

fn permission(share: Share) -> Value {
    json!({"UserId":id(share.user_id),"CanEdit":share.can_edit})
}

async fn read(c: &Catalog, raw: &str) -> HttpResult<Playlist> {
    let list = validation::path_id("playlistId", raw)?;
    Ok(playlists::read(&c.pool, c.actor, list)
        .await
        .map_err(failure)?)
}

async fn details(c: Catalog, Path(raw): Path<String>) -> HttpResult<Json<Value>> {
    let list = read(&c, &raw).await?;
    let ids: Vec<_> = list.items.into_iter().map(id).collect();
    let shares: Vec<_> = list.shares.into_iter().map(permission).collect();
    Ok(Json(
        json!({"ItemIds":ids,"OpenAccess":list.public,"Shares":shares}),
    ))
}

async fn items(c: Catalog, Path(raw): Path<String>) -> HttpResult<Json<ItemPage>> {
    let list = validation::path_id("playlistId", &raw)?;
    let result = playlists::page(
        &c.pool,
        c.actor,
        list,
        c.options.start_index,
        c.options.limit,
    )
    .await
    .map_err(failure)?;
    let Json(mut page) = c.page(result).await?;
    for item in &mut page.items {
        item["PlaylistItemId"] = item["Id"].clone();
    }
    Ok(Json(page))
}

async fn edit(c: Catalog, raw: &str, change: Edit) -> HttpResult<StatusCode> {
    let list = validation::path_id("playlistId", raw)?;
    playlists::edit(&c.pool, c.actor, list, change)
        .await
        .map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn add(c: Catalog, Path(raw): Path<String>, uri: Uri) -> HttpResult<StatusCode> {
    let ids = query_ids(&uri, "ids")?;
    let position = argument(&uri, "position")
        .map(|index| number("position", &index))
        .transpose()?;
    edit(c, &raw, Edit::Add { ids, position }).await
}

async fn remove(c: Catalog, Path(raw): Path<String>, uri: Uri) -> HttpResult<StatusCode> {
    edit(c, &raw, Edit::Remove(query_ids(&uri, "entryIds")?)).await
}

async fn move_item(
    c: Catalog,
    Path((raw, item, index)): Path<(String, String, String)>,
) -> HttpResult<StatusCode> {
    let item = validation::path_id("itemId", &item)?;
    let index = number("newIndex", &index)?;
    edit(c, &raw, Edit::Move { item, index }).await
}

async fn users(c: Catalog, Path(raw): Path<String>) -> HttpResult<Json<Vec<Value>>> {
    let list = read(&c, &raw).await?;
    if c.actor != list.owner {
        return Err(StatusCode::FORBIDDEN.into());
    }
    Ok(Json(list.shares.into_iter().map(permission).collect()))
}

async fn user(c: Catalog, Path((raw, target)): Path<(String, String)>) -> HttpResult<Json<Value>> {
    let user_id = validation::path_id("userId", &target)?;
    let list = read(&c, &raw).await?;
    if c.actor != list.owner && c.actor != user_id {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let share = if user_id == list.owner {
        Share {
            user_id,
            can_edit: true,
        }
    } else {
        list.shares
            .into_iter()
            .find(|row| row.user_id == user_id)
            .ok_or(StatusCode::NOT_FOUND)?
    };
    Ok(Json(permission(share)))
}

#[derive(Deserialize)]
struct ChangePermission {
    #[serde(rename = "CanEdit", alias = "canEdit")]
    can_edit: Option<bool>,
}

async fn set_user(
    c: Catalog,
    Path((raw, target)): Path<(String, String)>,
    Json(data): Json<ChangePermission>,
) -> HttpResult<StatusCode> {
    let list = validation::path_id("playlistId", &raw)?;
    let user_id = validation::path_id("userId", &target)?;
    if let Some(can_edit) = data.can_edit {
        playlists::share(&c.pool, c.actor, list, user_id, Some(can_edit))
            .await
            .map_err(failure)?;
    } else if read(&c, &raw).await?.owner != c.actor {
        return Err(StatusCode::FORBIDDEN.into());
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn unshare(
    c: Catalog,
    Path((raw, target)): Path<(String, String)>,
) -> HttpResult<StatusCode> {
    let list = validation::path_id("playlistId", &raw)?;
    let user_id = validation::path_id("userId", &target)?;
    playlists::share(&c.pool, c.actor, list, user_id, None)
        .await
        .map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}
