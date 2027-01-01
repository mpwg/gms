// SPDX-License-Identifier: AGPL-3.0-or-later

//! Favorites and played state belong to the authenticated account.

use axum::{
    Json, Router,
    body::HttpBody,
    extract::{FromRequest, FromRequestParts, Path, Query, Request, rejection::JsonRejection},
    http::{Method, StatusCode, request::Parts},
    response::Result as HttpResult,
    routing::{get, post},
};
use gms_store::user_data::{self, Update, UserData};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{ApiResult, sessions, validation};

pub fn routes() -> Router<PgPool> {
    Router::new()
        .route("/UserItems/{itemId}/UserData", get(read).post(update))
        .route(
            "/UserFavoriteItems/{itemId}",
            post(favorite).delete(favorite),
        )
        .route("/UserPlayedItems/{itemId}", post(played).delete(played))
}

#[derive(Deserialize)]
struct AccountQuery {
    #[serde(rename = "userId", alias = "UserId")]
    user_id: Option<Uuid>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Changes {
    #[serde(alias = "userId")]
    user_id: Option<Uuid>,
    #[serde(alias = "itemId")]
    item_id: Option<Uuid>,
    #[serde(alias = "isFavorite")]
    is_favorite: Option<bool>,
    #[serde(alias = "played")]
    played: Option<bool>,
}

struct Target {
    pool: PgPool,
    actor: Uuid,
    // UpdateItemUserData checks the media type before validating this value.
    item_id: String,
}

impl FromRequestParts<PgPool> for Target {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> ApiResult<Self> {
        let session = sessions::current(pool, &parts.headers).await?;
        let Query(query) = Query::<AccountQuery>::from_request_parts(parts, pool)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        if query.user_id.is_some_and(|id| id != session.user_id) {
            return Err(StatusCode::FORBIDDEN);
        }
        let Path(item_id) = Path::<String>::from_request_parts(parts, pool)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        Ok(Self {
            pool: pool.clone(),
            actor: session.user_id,
            item_id,
        })
    }
}

pub(crate) fn dto(data: UserData) -> Value {
    let id = data.item_id.simple().to_string();
    let mut result = json!({
        "Key": id,
        "ItemId": id,
        "PlaybackPositionTicks": data.position_ticks,
        "PlayCount": data.play_count,
        "IsFavorite": data.is_favorite,
        "Played": data.played,
    });
    if let Some(date) = data.last_played_date {
        result["LastPlayedDate"] = json!(date);
    }
    if let Some(runtime) = data.runtime_ticks.filter(|&value| value > 0)
        && data.position_ticks > 0
    {
        let percent = 100.0 * data.position_ticks as f64 / runtime as f64;
        result["PlayedPercentage"] = json!(percent.min(100.0));
    }
    result
}

fn response(result: sqlx::Result<Option<UserData>>) -> HttpResult<Json<Value>> {
    let data = result
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(dto(data)))
}

impl Target {
    fn id(&self) -> HttpResult<Uuid> {
        Uuid::parse_str(&self.item_id).map_err(|_| {
            validation::invalid(json!({
                "itemId": [format!("The value '{}' is not valid.", self.item_id)]
            }))
            .into()
        })
    }

    async fn save(&self, changes: Changes) -> HttpResult<Json<Value>> {
        if changes.user_id.is_some_and(|id| id != self.actor) {
            return Err(StatusCode::FORBIDDEN.into());
        }
        let item_id = self.id()?;
        if changes.item_id.is_some_and(|id| id != item_id)
            || (changes.played.is_none() && changes.is_favorite.is_none())
        {
            return Err(StatusCode::BAD_REQUEST.into());
        }
        let patch = Update {
            played: changes.played,
            is_favorite: changes.is_favorite,
        };
        response(user_data::update(&self.pool, self.actor, item_id, patch).await)
    }
}

async fn read(target: Target) -> HttpResult<Json<Value>> {
    response(user_data::get(&target.pool, target.actor, target.id()?).await)
}

async fn update(target: Target, request: Request) -> HttpResult<Json<Value>> {
    let empty = request.body().size_hint().exact() == Some(0);
    match Json::<Changes>::from_request(request, &()).await {
        Ok(Json(changes)) => target.save(changes).await,
        Err(JsonRejection::MissingJsonContentType(_)) => Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(json!({
                "type":"https://tools.ietf.org/html/rfc9110#section-15.5.16",
                "title":"Unsupported Media Type",
                "status":415
            })),
        )
            .into()),
        Err(JsonRejection::JsonSyntaxError(_)) if empty => {
            Err(validation::missing("userDataDto", true).into())
        }
        Err(_) => Err(StatusCode::BAD_REQUEST.into()),
    }
}

async fn favorite(target: Target, method: Method) -> HttpResult<Json<Value>> {
    target
        .save(Changes {
            is_favorite: Some(method == Method::POST),
            ..Changes::default()
        })
        .await
}

async fn played(target: Target, method: Method) -> HttpResult<Json<Value>> {
    target
        .save(Changes {
            played: Some(method == Method::POST),
            ..Changes::default()
        })
        .await
}
