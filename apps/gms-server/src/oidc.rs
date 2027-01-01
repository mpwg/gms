// SPDX-License-Identifier: AGPL-3.0-or-later

//! Browser confirmation for one account link or one requesting media device.

mod flows;
mod provider;
mod transport;

use crate::{ApiResult, PublicOrigin, activation, browser};
use axum::{
    Extension, Form, Router,
    extract::{
        DefaultBodyLimit, Query, State,
        rejection::{FormRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::map_response,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use flows::Step;
use gms_auth::form;
use gms_store::{
    oidc::{self, Identity},
    quick_connect::QuickError,
    sessions::SessionError,
};
use sqlx::PgPool;

use provider::Settings;
use serde::Deserialize;
use std::{fs::File, io::Read, path::Path, sync::Arc};
use transport::Transport;
use url::Url;
use zeroize::Zeroizing;

/// Optional provider and outstanding browser requests for this server process.
#[derive(Clone)]
pub struct Oidc(Arc<Site>);

struct Site {
    origin: PublicOrigin,
    settings: Settings,
    http: Transport,
    flows: flows::Flows,
    requests: tokio::sync::Semaphore,
    discovery: std::sync::Mutex<Option<bool>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    issuer: String,
    client_id: String,
    client_secret: String,
}

impl Oidc {
    pub(crate) fn discovery_status(&self) -> Option<bool> {
        *self.0.discovery.lock().ok()?
    }

    /// Only fetch metadata and signing keys. No authorization code, browser
    /// state or credentials are sent when an administrator tests discovery.
    pub(crate) async fn check_discovery(&self) -> Result<(), StatusCode> {
        let _permit = self
            .0
            .requests
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let connected = provider::discover(&self.0.settings, &self.0.http)
            .await
            .is_ok();
        *self
            .0
            .discovery
            .lock()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)? = Some(connected);
        Ok(())
    }

    /// Validate local configuration at startup. Provider discovery happens
    /// only when someone explicitly requests OpenID Connect.
    pub fn from_file(path: &Path, origin: &PublicOrigin) -> Result<Self, &'static str> {
        const INVALID: &str = "GMS_OIDC_FILE must contain a valid provider configuration";
        const LIMIT: u64 = 16 * 1024;
        if !origin.as_str().starts_with("https://") {
            return Err("OpenID Connect requires an HTTPS GMS_PUBLIC_ORIGIN");
        }
        let file = File::open(path).map_err(|_| INVALID)?;
        if !file.metadata().is_ok_and(|info| info.is_file()) {
            return Err(INVALID);
        }
        let mut bytes = Zeroizing::new(Vec::new());
        if file
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| INVALID)?
            > LIMIT as usize
        {
            return Err(INVALID);
        }
        let Config {
            issuer,
            client_id,
            client_secret,
        } = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
        let url = Url::parse(&issuer).map_err(|_| INVALID)?;
        if issuer.len() > 2048
            || (issuer != url.as_str() && issuer != url.origin().ascii_serialization())
            || url.query().is_some()
            || url.fragment().is_some()
            || [&client_id, &client_secret]
                .iter()
                .any(|field| field.trim().is_empty() || field.contains(char::is_control))
        {
            return Err(INVALID);
        }
        let settings = Settings {
            issuer,
            client_id,
            client_secret,
            redirect_uri: format!("{}/oidc/callback", origin.as_str()),
        };
        Ok(Self::new(origin.clone(), settings, Transport::new(&url)?))
    }

    fn new(origin: PublicOrigin, settings: Settings, http: Transport) -> Self {
        Self(Arc::new(Site {
            origin,
            settings,
            http,
            flows: Default::default(),
            requests: tokio::sync::Semaphore::new(8),
            discovery: Default::default(),
        }))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Link,
    Login,
}

impl Purpose {
    fn path(self) -> &'static str {
        match self {
            Self::Link => "/oidc/link",
            Self::Login => "/oidc/login",
        }
    }
}

type Enabled = Option<Extension<Oidc>>;
const COOKIE: &str = "__Host-gms-oidc";
const CONFIRM: &str = "/oidc/confirm";

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route(
            Purpose::Link.path(),
            get(start_link).head(no_head).post(link),
        )
        .route(
            Purpose::Login.path(),
            get(start_login).head(no_head).post(login),
        )
        .route("/oidc/callback", get(callback).head(no_head))
        .route(CONFIRM, get(confirm))
        .route_layer(DefaultBodyLimit::max(16 * 1024))
        .route_layer(map_response(private))
}

async fn private(mut response: Response) -> Response {
    let status = response.status();
    let title = match status {
        StatusCode::SERVICE_UNAVAILABLE => "Sign-in unavailable",
        StatusCode::TOO_MANY_REQUESTS => "Please try again later",
        StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN => "Confirmation failed",
        _ => return activation::private(response).await,
    };
    if !response.headers().contains_key(header::CONTENT_TYPE) {
        response=(status, activation::page(title,"<p>Close this page and start again. Local sign-in remains available in your media app.</p>")).into_response();
    }
    activation::private(response).await
}

fn site(enabled: Enabled, headers: &HeaderMap, post: bool) -> ApiResult<Arc<Site>> {
    let Extension(Oidc(site)) = enabled.ok_or(StatusCode::NOT_FOUND)?;
    site.origin.check(headers, post)?;
    Ok(site)
}

fn secret(headers: &HeaderMap) -> ApiResult<&str> {
    browser::cookie(headers, COOKIE).ok_or(StatusCode::FORBIDDEN)
}

fn with_cookie(mut response: Response, value: &str) -> Response {
    let age = if value.is_empty() { 0 } else { flows::LIFETIME };
    let mut cookie = HeaderValue::from_str(&format!(
        "{COOKIE}={value}; Max-Age={age}; Path=/; Secure; HttpOnly; SameSite=Lax"
    ))
    .expect("generated cookie contains only hex digits");
    cookie.set_sensitive(true);
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    response
}

async fn no_head(enabled: Enabled) -> StatusCode {
    if enabled.is_some() {
        StatusCode::METHOD_NOT_ALLOWED
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn start_link(enabled: Enabled, headers: HeaderMap) -> ApiResult<Response> {
    start(enabled, &headers, Purpose::Link).await
}

async fn start_login(enabled: Enabled, headers: HeaderMap) -> ApiResult<Response> {
    start(enabled, &headers, Purpose::Login).await
}

async fn start(enabled: Enabled, headers: &HeaderMap, purpose: Purpose) -> ApiResult<Response> {
    let site = site(enabled, headers, false)?;
    let _permit = site
        .requests
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let flow = provider::begin(&site.settings, &site.http)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let secret = site.flows.insert(
        purpose,
        Step::Redirect {
            state: flow.state,
            pending: Box::new(flow.pending),
        },
        browser::cookie(headers, COOKIE),
    )?;
    Ok(with_cookie(
        Redirect::to(flow.url.as_str()).into_response(),
        &secret,
    ))
}

#[derive(Deserialize)]
struct Callback {
    state: String,
    code: Option<String>,
    error: Option<String>,
    iss: Option<String>,
}

async fn callback(
    enabled: Enabled,
    headers: HeaderMap,
    query: Result<Query<Callback>, QueryRejection>,
) -> ApiResult<Response> {
    let site = site(enabled, &headers, false)?;
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let _permit = site
        .requests
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let (purpose, pending) = site.flows.exchange(secret(&headers)?, &query.state)?;
    if query.error.is_some() || query.iss.is_some_and(|iss| iss != site.settings.issuer) {
        return Err(StatusCode::FORBIDDEN);
    }
    let code = query
        .code
        .filter(|code| !code.is_empty() && code.len() <= 4096)
        .ok_or(StatusCode::FORBIDDEN)?;
    let principal = provider::finish(*pending, code, &site.http)
        .await
        .map_err(|_| StatusCode::FORBIDDEN)?;
    let grant = site.flows.insert(purpose, Step::Confirm(principal), None)?;
    Ok(with_cookie(Redirect::to(CONFIRM).into_response(), &grant))
}

async fn confirm(enabled: Enabled, headers: HeaderMap) -> ApiResult<Response> {
    let site = site(enabled, &headers, false)?;
    let token = secret(&headers)?;
    let (purpose, issuer, subject) = site.flows.view(token)?;
    let (title, fields, submit) = match purpose {
        Purpose::Link => (
            "Link your account",
            r#"<p>Enter your existing GMS credentials to link this identity. Your local password will keep working.</p>
<label>Username<input name="username" autocomplete="username" required></label>
<label>Password<input type="password" name="password" autocomplete="current-password" required></label>"#,
            "Link account",
        ),
        Purpose::Login => (
            "Approve a device",
            r#"<p>Enter the Quick Connect code shown on your own device. Never enter a code someone sent you.</p>
<label>Six-digit code<input name="code" inputmode="numeric" pattern="[0-9]{6}" maxlength="6" autocomplete="off" required></label>"#,
            "Approve device",
        ),
    };
    let path = purpose.path();
    let proof = form::proof(token, site.origin.as_str(), path);
    let mut response=activation::page(title,&format!(r#"<p>Provider<br><bdi>{}</bdi></p><p>Account ID<br><bdi>{}</bdi></p>
<form action="{path}" method="post"><input type="hidden" name="proof" value="{proof}">{fields}<button>{submit}</button></form>"#,browser::escape(&issuer), browser::escape(&subject))).into_response();
    // A cross-origin redirect never displays a form. Only the clean page
    // needs a same-origin referrer policy so the POST carries its Origin.
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    Ok(response)
}

fn verified(
    site: &Site,
    headers: &HeaderMap,
    proof: &str,
    purpose: Purpose,
) -> ApiResult<provider::Principal> {
    let token = secret(headers)?;
    if !form::valid(token, site.origin.as_str(), purpose.path(), proof) {
        return Err(StatusCode::FORBIDDEN);
    }
    site.flows.confirm(token, purpose)
}

impl provider::Principal {
    fn identity(&self) -> Identity<'_> {
        Identity {
            issuer: &self.issuer,
            subject: &self.subject,
        }
    }
}

fn completed(result: ApiResult<()>, title: &str, description: &str) -> Response {
    let response = match result {
        Ok(()) => activation::page(title, description).into_response(),
        Err(status) => (
            status,
            activation::page(
                "Confirmation failed",
                "<p>Close this page and start again. Your local sign-in is still available.</p>",
            ),
        )
            .into_response(),
    };
    with_cookie(response, "")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    proof: String,
    username: String,
    password: String,
}

async fn link(
    State(pool): State<PgPool>,
    enabled: Enabled,
    headers: HeaderMap,
    body: Result<Form<Link>, FormRejection>,
) -> ApiResult<Response> {
    let site = site(enabled, &headers, true)?;
    let Form(input) = body.map_err(|_| StatusCode::BAD_REQUEST)?;
    let principal = verified(&site, &headers, &input.proof, Purpose::Link)?;
    let result = oidc::link(&pool, principal.identity(), &input.username, input.password)
        .await
        .map(|_| ())
        .map_err(|error| match error {
            SessionError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::FORBIDDEN,
        });
    Ok(completed(
        result,
        "Account linked",
        "<p>You can close this page. Start Quick Connect in your media app to sign in on a device.</p>",
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    proof: String,
    code: String,
}

async fn login(
    State(pool): State<PgPool>,
    enabled: Enabled,
    headers: HeaderMap,
    body: Result<Form<Login>, FormRejection>,
) -> ApiResult<Response> {
    let site = site(enabled, &headers, true)?;
    let Form(input) = body.map_err(|_| StatusCode::BAD_REQUEST)?;
    let principal = verified(&site, &headers, &input.proof, Purpose::Login)?;
    let result = oidc::authorize_device(&pool, principal.identity(), &input.code)
        .await
        .map_err(|error| match error {
            QuickError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            QuickError::Limited => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::FORBIDDEN,
        });
    Ok(completed(
        result,
        "Device approved",
        "<p>Return to your media app to finish signing in. You can close this page.</p>",
    ))
}

#[cfg(test)]
mod tests;
