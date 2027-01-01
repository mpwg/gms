// SPDX-License-Identifier: AGPL-3.0-or-later

//! Server settings and explicit probes of previously registered integrations.

use super::{
    Browser,
    browser::Change,
    reject,
    view::{self, Worker},
};
use crate::{
    Hls, Managers, Oidc,
    managers::{Check, Status},
};
use axum::{
    Extension, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{Html, Redirect, Response},
    routing::{get, post},
};
use gms_store::{
    api_keys::MasterKey,
    managed::Service,
    server_settings::{self, Settings},
};
use sqlx::PgPool;
use std::{fmt::Write, sync::Arc};
use uuid::Uuid;

pub(super) const INDEX: &str = "/admin/server";
const VIDEO: &str = "/admin/server/video";
const REFRESH: &str = "/admin/server/refresh";
const OIDC_CHECK: &str = "/admin/server/oidc/check";

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route(INDEX, get(page))
        .route(VIDEO, post(video))
        .route(REFRESH, post(refresh))
        .route(OIDC_CHECK, post(check_oidc))
        .route("/admin/server/managers/{instance}/check", post(check))
}

async fn page(
    State(pool): State<PgPool>,
    browser: Browser,
    managers: Option<Extension<Managers>>,
    master: Option<Extension<Arc<MasterKey>>>,
    hls: Option<Extension<Hls>>,
    oidc: Option<Extension<Oidc>>,
) -> Result<Html<String>, Response> {
    let settings = server_settings::load(&pool, browser.session.user_id)
        .await
        .map_err(|e| reject(crate::account_status(e)))?;
    let list = match managers {
        Some(service) => service
            .statuses(&pool, browser.session.user_id)
            .await
            .map_err(reject)?,
        None => Vec::new(),
    };
    let worker = match hls {
        Some(worker) => Worker::probe(&worker).await,
        None => Worker::Unconfigured,
    };
    let status = match worker {
        Worker::Unconfigured => "Not configured",
        Worker::Reachable => "Reachable",
        Worker::Unavailable => "Unavailable",
    };
    let mut out = format!(
        r#"<div class="columns"><section><h2>Server configuration</h2>
        <dl class="settings"><div><dt>Géhri Media Server</dt><dd>{}</dd></div>
        <div><dt>HLS worker</dt><dd>{status}</dd></div></dl>"#,
        env!("CARGO_PKG_VERSION")
    );
    if master.is_some() {
        out.push_str(r#"<p><a href="/admin/server/keys">Integration keys</a></p>"#);
    } else {
        out.push_str("<p>Set GMS_KEY_FILE to manage integration keys.</p>");
    }
    out.push_str("</section><section><h2>Library managers</h2>");
    if list.is_empty() {
        out.push_str("<p>No managers configured.</p>");
    } else {
        out.push_str("<p>Results reflect the last manual check since startup. Checking a connection does not start a scan.</p><ul>");
        for row in list {
            manager(&mut out, &browser, row);
        }
        out.push_str("</ul>");
    }
    out.push_str("</section>");
    controls(&mut out, &browser, settings);
    oidc_panel(&mut out, &browser, oidc.as_deref());
    out.push_str("</div>");
    Ok(Html(view::frame(&browser, INDEX, INDEX, &out)))
}

fn oidc_panel(out: &mut String, browser: &Browser, provider: Option<&Oidc>) {
    out.push_str("<section><h2>OpenID Connect</h2>");
    if let Some(provider) = provider {
        let status = match provider.discovery_status() {
            None => "No manual check since startup.",
            Some(true) => "Last manual check passed.",
            Some(false) => "Last manual check failed.",
        };
        write!(
            out,
            r#"<p>{status} Results reset when GMS restarts.</p>
            {}<button>Check discovery and signing keys</button></form>"#,
            browser.start_form(OIDC_CHECK)
        )
        .unwrap();
    } else {
        out.push_str("<p>To enable OpenID Connect, set GMS_OIDC_FILE and use HTTPS for GMS_PUBLIC_ORIGIN.</p>");
    }
    out.push_str("</section>");
}

fn controls(out: &mut String, browser: &Browser, settings: Settings) {
    let (off, on, status) = if settings.allow_video_transcoding {
        ("", " selected", "Unavailable")
    } else {
        (" selected", "", "Disabled")
    };
    write!(out,r#"<section><h2>Video</h2>
        <dl class="settings"><div><dt>Video transcoding</dt><dd>{status}</dd></div>
        <div><dt>Hardware acceleration</dt><dd>Unavailable</dd></div>
        <div><dt>Video capacity</dt><dd>0 jobs</dd></div></dl>
        <p>This build has no video encoder. The policy leaves Direct Play and HLS remuxing unchanged.</p>
        {}<label>Video transcoding policy<select name="video">
        <option value="off"{off}>Disabled</option><option value="on"{on}>Allow when available</option>
        </select></label><button>Save video policy</button></form></section>"#,browser.start_form(VIDEO)).unwrap();
    let value = settings
        .refresh_minutes
        .map(|v| v.to_string())
        .unwrap_or_default();
    write!(out,r#"<section><h2>Automatic refresh</h2>
        <p>Set the idle interval for Sonarr and Radarr. Leave it empty to turn off automatic checks. Notifications and manual updates still work.</p>
        {}<label>Minutes between checks<input type="number" name="minutes" value="{value}" min="1" max="1440" placeholder="Off"></label>
        <button>Save schedule</button></form></section>"#,browser.start_form(REFRESH)).unwrap();
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum Permission {
    On,
    Off,
}
signed_form!(Policy { video: Permission });
signed_form!(Schedule { minutes: String });

async fn video(
    State(pool): State<PgPool>,
    Change(browser, form): Change<Policy>,
) -> Result<Redirect, Response> {
    server_settings::set_video(
        &pool,
        browser.session.user_id,
        matches!(form.video, Permission::On),
    )
    .await
    .map_err(|e| reject(crate::account_status(e)))?;
    Ok(Redirect::to(INDEX))
}

async fn refresh(
    State(pool): State<PgPool>,
    Change(browser, form): Change<Schedule>,
) -> Result<Redirect, Response> {
    let minutes = if form.minutes.is_empty() {
        None
    } else {
        Some(
            form.minutes
                .parse::<u16>()
                .map_err(|_| reject(StatusCode::BAD_REQUEST))?,
        )
    };
    server_settings::set_refresh(&pool, browser.session.user_id, minutes)
        .await
        .map_err(|e| reject(crate::account_status(e)))?;
    Ok(Redirect::to(INDEX))
}

fn manager(out: &mut String, browser: &Browser, row: Status) {
    let instance = row.instance;
    let name = match row.service {
        Some(Service::Radarr) => "Radarr",
        Some(Service::Sonarr) => "Sonarr",
        None => {
            write!(
                out,
                "<li><div>Registration unavailable<small>{instance}</small></div></li>"
            )
            .unwrap();
            return;
        }
    };
    let status = match row.last_check {
        None => "Not checked",
        Some(Check::Connected) => "Connected",
        Some(Check::Failed) => "Connection failed",
    };
    let path = format!("{INDEX}/managers/{instance}/check");
    write!(out, r#"<li><div>{name}<small>{instance}</small><small>{status}</small></div>
        {}<button class="quiet" aria-label="Test {name} connection for {instance}">Test connection</button></form></li>"#,browser.start_form(&path)).unwrap();
}

signed_form!(Probe {});

async fn check_oidc(
    provider: Option<Extension<Oidc>>,
    Change(_, _): Change<Probe>,
) -> Result<Redirect, Response> {
    let provider = provider.ok_or_else(|| reject(StatusCode::NOT_FOUND))?;
    provider.check_discovery().await.map_err(reject)?;
    Ok(Redirect::to(INDEX))
}

async fn check(
    State(pool): State<PgPool>,
    service: Option<Extension<Managers>>,
    Path(instance): Path<Uuid>,
    Change(_, _): Change<Probe>,
) -> Result<Redirect, Response> {
    let service = service.ok_or_else(|| reject(StatusCode::NOT_FOUND))?;
    service.check(&pool, instance).await.map_err(reject)?;
    Ok(Redirect::to(INDEX))
}
