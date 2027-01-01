// SPDX-License-Identifier: AGPL-3.0-or-later

//! View settings belong to a single account, client name and display ID.

use std::collections::BTreeMap;

use axum::{
    Json, Router,
    body::HttpBody,
    extract::{FromRequest, FromRequestParts, Path, Query, Request, rejection::JsonRejection},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response, Result as HttpResult},
    routing::get,
};
use gms_store::display_preferences::{self as store, Custom, Preferences};
use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{ApiResult, sessions, validation};

pub(super) fn routes() -> Router<PgPool> {
    Router::new().route(
        "/DisplayPreferences/{displayPreferencesId}",
        get(read).post(update),
    )
}

#[derive(Deserialize)]
struct Options {
    #[serde(rename = "userId", alias = "UserId")]
    user_id: Option<String>,
    #[serde(alias = "Client")]
    client: Option<String>,
}

struct View {
    pool: PgPool,
    actor: Uuid,
    id: Uuid,
    client: String,
}

// Compatibility identifier only. Jellyfin's named views use UTF-16LE
// bytes and the mixed-endian GUID layout. Authorization uses the session.
fn display_id(name: &str) -> Uuid {
    Uuid::parse_str(name).unwrap_or_else(|_| {
        let bytes: Vec<_> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        Uuid::from_bytes_le(Md5::digest(bytes).into())
    })
}

impl FromRequestParts<PgPool> for View {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> Result<Self, Self::Rejection> {
        let actor = sessions::current(pool, &parts.headers)
            .await
            .map_err(IntoResponse::into_response)?
            .user_id;
        let Query(options) =
            Query::<Options>::try_from_uri(&parts.uri).map_err(IntoResponse::into_response)?;
        if let Some(user) = options.user_id
            && validation::path_id("userId", &user)? != actor
        {
            return Err(StatusCode::FORBIDDEN.into_response());
        }
        let client = options
            .client
            .filter(|c| !c.trim().is_empty())
            .ok_or_else(|| validation::missing("client", false))?;
        if client.chars().count() > 256 || client.contains(char::is_control) {
            return Err(validation::invalid(
                json!({"client":validation::invalid_value(&client)}),
            ));
        }
        let Path(name) = Path::<String>::from_request_parts(parts, pool)
            .await
            .map_err(IntoResponse::into_response)?;
        Ok(Self {
            pool: pool.clone(),
            actor,
            id: display_id(&name),
            client,
        })
    }
}

fn defaults(saved: bool) -> Custom {
    let optional = || saved.then(String::new);
    Custom::from([
        ("chromecastVersion".into(), Some("stable".into())),
        (
            "skipForwardLength".into(),
            Some(if saved { "15000" } else { "30000" }.into()),
        ),
        (
            "skipBackLength".into(),
            Some(if saved { "15000" } else { "10000" }.into()),
        ),
        (
            "enableNextVideoInfoOverlay".into(),
            Some(if saved { "True" } else { "False" }.into()),
        ),
        ("tvhome".into(), optional()),
        ("dashboardTheme".into(), optional()),
    ])
}

async fn read(view: View) -> ApiResult<Json<Value>> {
    let saved = store::load(&view.pool, view.actor, &view.client, view.id)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let mut custom = defaults(saved.is_some());
    let data = saved.unwrap_or_else(|| Preferences {
        sort_by: "SortName".into(),
        descending: false,
        remember_indexing: false,
        remember_sorting: false,
        vertical: false,
        show_backdrop: true,
        show_sidebar: false,
        custom: Custom::new(),
    });
    custom.extend(data.custom);
    Ok(Json(json!({
        "Id":view.id,"Client":view.client,"CustomPrefs":custom,
        "SortBy":data.sort_by,"SortOrder":if data.descending{"Descending"}else{"Ascending"},
        "RememberIndexing":data.remember_indexing,"RememberSorting":data.remember_sorting,
        "ScrollDirection":if data.vertical{"Vertical"}else{"Horizontal"},
        "ShowBackdrop":data.show_backdrop,"ShowSidebar":data.show_sidebar,
        "PrimaryImageHeight":250,"PrimaryImageWidth":250
    })))
}

// The route selects the account, view and client. Never redirect a write
// using the echo fields from an earlier response in the JSON body.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Input {
    #[serde(alias = "sortBy")]
    sort_by: Option<String>,
    #[serde(alias = "sortOrder")]
    sort_order: Option<String>,
    #[serde(alias = "scrollDirection")]
    scroll_direction: Option<String>,
    #[serde(alias = "rememberIndexing", default)]
    remember_indexing: bool,
    #[serde(alias = "rememberSorting", default)]
    remember_sorting: bool,
    #[serde(alias = "showSidebar", default)]
    show_sidebar: bool,
    #[serde(alias = "showBackdrop")]
    show_backdrop: Option<bool>,
    #[serde(alias = "customPrefs")]
    custom_prefs: Option<BTreeMap<String, Option<Scalar>>>,
}

// Jellyfin 12.4 accepts these scalar values and reads them back as strings.
#[derive(Deserialize)]
#[serde(untagged)]
enum Scalar {
    Text(String),
    Number(serde_json::Number),
    Boolean(bool),
}

impl Scalar {
    fn into_string(self) -> String {
        match self {
            Self::Text(value) => value,
            Self::Number(value) => value.to_string(),
            Self::Boolean(value) => value.to_string(),
        }
    }
}

fn invalid_body(path: &str) -> Response {
    validation::invalid(json!({
        "displayPreferences":["The displayPreferences field is required."],
        (path):["The JSON value is invalid."]
    }))
}

async fn parse(request: Request) -> HttpResult<Input> {
    let empty = request.body().size_hint().exact() == Some(0);
    let raw = match Json::<Box<RawValue>>::from_request(request, &()).await {
        Ok(Json(value)) if value.get() == "null" => {
            return Err(validation::missing("displayPreferences", true).into());
        }
        Ok(Json(value)) if !value.get().starts_with('{') => return Err(invalid_body("$").into()),
        Ok(Json(value)) => value,
        Err(JsonRejection::MissingJsonContentType(_)) => {
            return Err(validation::unsupported_media_type().into());
        }
        Err(JsonRejection::JsonSyntaxError(_)) if empty => {
            return Err(validation::missing("displayPreferences", true).into());
        }
        Err(JsonRejection::JsonSyntaxError(_)) => return Err(invalid_body("$").into()),
        Err(error) => return Err(error.into_response().into()),
    };
    let mut decoder = serde_json::Deserializer::from_str(raw.get());
    Ok(
        serde_path_to_error::deserialize(&mut decoder).map_err(|error| {
            let path = error.path().to_string();
            if path == "." {
                invalid_body("$")
            } else {
                invalid_body(&format!("$.{path}"))
            }
        })?,
    )
}

fn choice(raw: Option<&str>, field: &str, first: &str, second: &str) -> HttpResult<bool> {
    let value = raw.unwrap_or(first);
    if value.eq_ignore_ascii_case(first) {
        return Ok(false);
    }
    if value.eq_ignore_ascii_case(second) {
        return Ok(true);
    }
    Err(validation::invalid(json!({
        "displayPreferences":["The displayPreferences field is required."],
        (format!("$.{field}")):validation::invalid_value(value)
    }))
    .into())
}

async fn update(view: View, request: Request) -> HttpResult<StatusCode> {
    let input = parse(request).await?;
    let sort_by = input.sort_by.unwrap_or_else(|| "SortName".into());
    let custom: Custom = input
        .custom_prefs
        .unwrap_or_default()
        .into_iter()
        .map(|(key, value)| (key, value.map(Scalar::into_string)))
        .collect();
    if sort_by.contains('\0')
        || custom.iter().any(|(key, value)| {
            key.contains('\0') || value.as_deref().is_some_and(|s| s.contains('\0'))
        })
    {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    let prefs = Preferences {
        sort_by,
        descending: choice(
            input.sort_order.as_deref(),
            "SortOrder",
            "Ascending",
            "Descending",
        )?,
        vertical: choice(
            input.scroll_direction.as_deref(),
            "ScrollDirection",
            "Horizontal",
            "Vertical",
        )?,
        remember_indexing: input.remember_indexing,
        remember_sorting: input.remember_sorting,
        show_sidebar: input.show_sidebar,
        show_backdrop: input.show_backdrop.unwrap_or(true),
        custom,
    };
    let saved = store::save(&view.pool, view.actor, &view.client, view.id, &prefs)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if !saved {
        return Err(StatusCode::FORBIDDEN.into());
    }
    Ok(StatusCode::NO_CONTENT)
}
