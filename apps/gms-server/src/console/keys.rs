// SPDX-License-Identifier: AGPL-3.0-or-later

//! Browser administration for integration keys.

use super::{Browser, browser::Change, reject, view};
use axum::{
    Extension, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{Html, Redirect, Response},
    routing::{get, post},
};
use gms_store::api_keys::{self, Error, MasterKey};
use sqlx::PgPool;
use std::{fmt::Write, sync::Arc};

const KEYS: &str = "/admin/server/keys";
const NEW: &str = "/admin/server/keys/new";
type Master = Option<Extension<Arc<MasterKey>>>;
type Page = Result<Html<String>, Response>;

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route(KEYS, get(list))
        .route(NEW, post(create))
        .route("/admin/server/keys/{id}/revoke", post(revoke))
}

fn failure(error: Error) -> Response {
    reject(match error {
        Error::Forbidden => StatusCode::FORBIDDEN,
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    })
}

async fn list(State(pool): State<PgPool>, browser: Browser, master: Master) -> Page {
    if master.is_none() {
        return Err(reject(StatusCode::SERVICE_UNAVAILABLE));
    }
    let keys = api_keys::summaries(&pool, browser.session.user_id)
        .await
        .map_err(failure)?;
    let mut out = String::from(r#"<div class="columns"><section><h2>Integration keys</h2>"#);
    if keys.is_empty() {
        out.push_str("<p>No integration keys yet.</p>");
    } else {
        out.push_str("<ul>");
        for key in keys {
            let path = format!("{KEYS}/{}/revoke", key.id);
            write!(out, r#"<li><div>{}<small>Key {} · Created {}</small><small>Last activity {}</small></div>
                {}<button class="quiet" aria-label="Revoke key {}">Revoke</button></form></li>"#,
                view::escape(&key.app), key.id, key.created, key.last_activity,
                browser.start_form(&path), key.id).unwrap();
        }
        out.push_str("</ul>");
    }
    write!(out, r#"</section><section><h2>New integration key</h2>{}
        <label>Application name<input name="app" maxlength="256" autocomplete="off" required></label>
        <button>Create key</button></form>
        <p>Use a separate key for each application so you can revoke access independently.</p>
        </section></div>"#, browser.start_form(NEW)).unwrap();
    Ok(Html(view::frame(&browser, "/admin/server", KEYS, &out)))
}

signed_form!(New { app: String });
signed_form!(Confirm {});

async fn create(
    State(pool): State<PgPool>,
    master: Master,
    Change(browser, values): Change<New>,
) -> Page {
    let Extension(master) = master.ok_or_else(|| reject(StatusCode::SERVICE_UNAVAILABLE))?;
    let key = api_keys::issue(&pool, browser.session.user_id, &master, &values.app)
        .await
        .map_err(failure)?;
    // The generator returns a fixed-length hexadecimal token. Keep it out of
    // attributes, links and all subsequent list responses.
    let out = format!(
        r#"<section><h2>Key {} for {}</h2>
        <p>Copy this key now. The administration page will not show it again.</p>
        <p><code>{}</code></p><p><a href="{KEYS}">Back to integration keys</a></p></section>"#,
        key.id,
        view::escape(&values.app),
        key.token.as_str()
    );
    Ok(Html(view::frame(&browser, "/admin/server", KEYS, &out)))
}

async fn revoke(
    State(pool): State<PgPool>,
    master: Master,
    Path(id): Path<i64>,
    Change(browser, _): Change<Confirm>,
) -> Result<Redirect, Response> {
    if master.is_none() {
        return Err(reject(StatusCode::SERVICE_UNAVAILABLE));
    }
    api_keys::revoke_id(&pool, browser.session.user_id, id)
        .await
        .map_err(failure)?;
    Ok(Redirect::to(KEYS))
}
