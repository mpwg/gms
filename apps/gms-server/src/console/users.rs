// SPDX-License-Identifier: AGPL-3.0-or-later

//! Browser account actions share policy and credential writes with the API.

mod render;

use super::{Browser, browser::Change, reject, view};
use crate::{account_status, activation as links};
use axum::{
    Router,
    extract::{Path, State},
    http::StatusCode,
    response::{Html, Redirect, Response},
    routing::{get, post},
};
use gms_store::{
    accounts::{self, Role},
    activation, administration,
    limits::{self, Limits},
    metadata, sessions,
};
use sqlx::PgPool;
use uuid::Uuid;

pub(super) const USERS: &str = "/admin/users";

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route(USERS, get(list))
        .route("/admin/users/new", post(create))
        .route("/admin/users/{user}", get(detail))
        .route("/admin/users/{user}/invite", post(invite))
        .route("/admin/users/{user}/password", post(password))
        .route("/admin/users/{user}/role", post(role))
        .route("/admin/users/{user}/libraries/{library}", post(grant))
        .route("/admin/users/{user}/devices/{session}/revoke", post(revoke))
        .route("/admin/users/{user}/limits", post(set_limits))
        .route("/admin/users/{user}/language", post(language))
}

type Page = Result<Html<String>, Response>;
type Updated = Result<Redirect, Response>;

fn saved(user: Uuid) -> Redirect {
    Redirect::to(&format!("{USERS}/{user}"))
}

async fn list(State(pool): State<PgPool>, browser: Browser) -> Page {
    let users = administration::list(&pool, browser.session.user_id)
        .await
        .map_err(|e| reject(account_status(e)))?;
    Ok(Html(view::frame(
        &browser,
        USERS,
        USERS,
        &render::list(&browser, &users),
    )))
}

async fn detail(State(pool): State<PgPool>, browser: Browser, Path(user): Path<Uuid>) -> Page {
    let data = administration::detail(&pool, browser.session.user_id, user)
        .await
        .map_err(|e| reject(account_status(e)))?;
    let path = format!("{USERS}/{user}");
    Ok(Html(view::frame(
        &browser,
        USERS,
        &path,
        &render::detail(&browser, &path, &data),
    )))
}

signed_form!(New { username: String });
signed_form!(Confirm {});
signed_form!(Password {
    password: String,
    confirm: String
});
signed_form!(Membership { role: String });
signed_form!(Grant { granted: bool });
signed_form!(Playback {
    max_streams: String,
    remote_bitrate: String
});
signed_form!(Language { language: String });

async fn create(State(pool): State<PgPool>, Change(browser, fields): Change<New>) -> Updated {
    let id = accounts::create_pending_user(&pool, browser.session.user_id, &fields.username)
        .await
        .map_err(|e| reject(account_status(e)))?;
    Ok(saved(id))
}

async fn invite(
    State(pool): State<PgPool>,
    Path(user): Path<Uuid>,
    Change(browser, _): Change<Confirm>,
) -> Page {
    let token = activation::issue(&pool, browser.session.user_id, user)
        .await
        .map_err(|e| reject(links::status(e)))?;
    let card = links::invitation(&browser.origin, &token).map_err(reject)?;
    let path = format!("{USERS}/{user}");
    let content = format!(
        r#"<section class="invite"><h2>One-time invitation</h2>{card}</section><a href="{path}">Return to account</a>"#
    );
    Ok(Html(view::frame(&browser, USERS, &path, &content)))
}

async fn password(
    State(pool): State<PgPool>,
    Path(user): Path<Uuid>,
    Change(browser, fields): Change<Password>,
) -> Updated {
    if fields.password != fields.confirm || fields.password.is_empty() {
        return Err(reject(StatusCode::BAD_REQUEST));
    }
    activation::assign(&pool, browser.session.user_id, user, fields.password)
        .await
        .map_err(|e| reject(links::status(e)))?;
    Ok(saved(user))
}

async fn role(
    State(pool): State<PgPool>,
    Path(user): Path<Uuid>,
    Change(browser, fields): Change<Membership>,
) -> Updated {
    let role = match fields.role.as_str() {
        "admin" => Role::Admin,
        "user" => Role::User,
        _ => return Err(reject(StatusCode::BAD_REQUEST)),
    };
    accounts::set_role(&pool, browser.session.user_id, user, role)
        .await
        .map_err(|e| reject(account_status(e)))?;
    Ok(saved(user))
}

async fn grant(
    State(pool): State<PgPool>,
    Path((user, library)): Path<(Uuid, Uuid)>,
    Change(browser, fields): Change<Grant>,
) -> Updated {
    accounts::set_grant(
        &pool,
        browser.session.user_id,
        user,
        library,
        fields.granted,
    )
    .await
    .map_err(|e| reject(account_status(e)))?;
    Ok(saved(user))
}

async fn revoke(
    State(pool): State<PgPool>,
    Path((user, session)): Path<(Uuid, Uuid)>,
    Change(browser, _): Change<Confirm>,
) -> Updated {
    sessions::revoke_device(&pool, browser.session.user_id, user, session)
        .await
        .map_err(super::denied)?;
    Ok(saved(user))
}

fn optional_number<T: std::str::FromStr>(input: &str) -> Result<Option<T>, StatusCode> {
    if input.is_empty() {
        Ok(None)
    } else {
        input.parse().map(Some).map_err(|_| StatusCode::BAD_REQUEST)
    }
}

async fn set_limits(
    State(pool): State<PgPool>,
    Path(user): Path<Uuid>,
    Change(browser, fields): Change<Playback>,
) -> Updated {
    let values = Limits {
        max_streams: optional_number(&fields.max_streams).map_err(reject)?,
        remote_bitrate: optional_number(&fields.remote_bitrate).map_err(reject)?,
    };
    limits::set(&pool, &browser.session, user, values)
        .await
        .map_err(|e| reject(crate::limits::status(e)))?;
    Ok(saved(user))
}

async fn language(
    State(pool): State<PgPool>,
    Path(user): Path<Uuid>,
    Change(browser, fields): Change<Language>,
) -> Updated {
    let tag = fields.language.trim();
    metadata::set_user_language(
        &pool,
        browser.session.user_id,
        user,
        (!tag.is_empty()).then_some(tag),
    )
    .await
    .map_err(|e| reject(crate::metadata::status(e)))?;
    Ok(saved(user))
}
