// SPDX-License-Identifier: AGPL-3.0-or-later

//! The browser console has its own cookies and never consumes client tokens.

#[macro_use]
mod browser;
mod libraries;
mod migration;
mod titles;
mod users;
mod view;

use browser::Browser;

use crate::{Hls, Managers, PublicOrigin};
use axum::{
    Extension, Form, Router,
    extract::{DefaultBodyLimit, State, rejection::FormRejection},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    middleware::map_response,
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use gms_auth::form;
use gms_store::{
    overview,
    sessions::{self, SessionError},
};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

const LOGIN: &str = "/admin/sign-in";
const LOGOUT: &str = "/admin/sign-out";
const HOME: &str = "/admin";
const PAGES: [(&str, &str); 5] = [
    (HOME, "Overview"),
    ("/admin/libraries", "Libraries"),
    ("/admin/users", "Users"),
    ("/admin/migration", "Migration"),
    ("/admin/server", "Server"),
];

pub(super) fn routes() -> Router<PgPool> {
    let mut routes = Router::new()
        .merge(users::routes())
        .merge(libraries::routes())
        .merge(migration::routes())
        // A 64 KiB text correction may take up to 3x its size when URL encoded.
        .merge(titles::routes().layer(DefaultBodyLimit::max(256 * 1024)))
        .route(LOGIN, get(challenge).post(sign_in))
        .route(LOGOUT, post(sign_out))
        .route("/admin/", get(|| async { Redirect::to(HOME) }))
        .route(
            "/admin/style.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("console/style.css"),
                )
            }),
        );
    for (path, _) in PAGES {
        if !matches!(path, users::USERS | migration::INDEX) {
            routes = routes.route(path, get(page));
        }
    }
    routes
        .route_layer(DefaultBodyLimit::max(16 * 1024))
        .route_layer(map_response(private))
}

async fn private(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY,HeaderValue::from_static(
        "default-src 'none'; style-src 'self'; img-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"));
    response
}

type Origin = Option<Extension<PublicOrigin>>;

struct Site {
    origin: String,
    challenge: &'static str,
    session: &'static str,
    flags: &'static str,
}

impl Site {
    fn check(origin: Origin, headers: &HeaderMap, post: bool) -> Result<Self, StatusCode> {
        let Extension(official) = origin.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let canonical = official.as_str();
        let (_, authority) = canonical
            .split_once("://")
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if headers.get_all(header::HOST).iter().count() != 1
            || !headers[header::HOST]
                .as_bytes()
                .eq_ignore_ascii_case(authority.as_bytes())
        {
            return Err(StatusCode::MISDIRECTED_REQUEST);
        }
        if post
            && (headers.get_all(header::ORIGIN).iter().count() != 1
                || headers[header::ORIGIN] != canonical)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let (challenge, session, flags) = if canonical.starts_with("https://") {
            (
                "__Host-gms-start",
                "__Host-gms-admin",
                "Path=/; Secure; HttpOnly; SameSite=Strict",
            )
        } else {
            // PublicOrigin allows cleartext solely on an explicit loopback origin.
            (
                "gms-local-start",
                "gms-local-admin",
                "Path=/admin; HttpOnly; SameSite=Strict",
            )
        };
        Ok(Self {
            origin: canonical.to_owned(),
            challenge,
            session,
            flags,
        })
    }

    fn set(&self, response: &mut Response, name: &str, value: &str, seconds: u32) {
        let mut cookie = HeaderValue::from_str(&format!(
            "{name}={value}; Max-Age={seconds}; {}",
            self.flags
        ))
        .expect("generated cookie values contain only hex digits");
        cookie.set_sensitive(true);
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut found = None;
    for line in headers.get_all(header::COOKIE) {
        for piece in line.to_str().ok()?.split(';') {
            let Some((key, value)) = piece.trim().split_once('=') else {
                continue;
            };
            if key == name
                && (found.replace(value).is_some()
                    || value.len() != 64
                    || !value.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return None;
            }
        }
    }
    found
}

fn reject(status: StatusCode) -> Response {
    (status, Html(view::error(status))).into_response()
}

fn denied(error: SessionError) -> Response {
    reject(match error {
        SessionError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        SessionError::Unauthorized => StatusCode::UNAUTHORIZED,
        SessionError::InvalidDevice | SessionError::Forbidden => StatusCode::FORBIDDEN,
    })
}

async fn challenge(origin: Origin, headers: HeaderMap) -> Response {
    let site = match Site::check(origin, &headers, false) {
        Ok(site) => site,
        Err(e) => return reject(e),
    };
    let Ok(start) = gms_auth::issue_token() else {
        return reject(StatusCode::SERVICE_UNAVAILABLE);
    };
    let mut response = Html(view::login(&form::proof(&start, &site.origin, LOGIN))).into_response();
    site.set(&mut response, site.challenge, &start, 600);
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    username: String,
    password: String,
    proof: String,
}

async fn sign_in(
    State(pool): State<PgPool>,
    origin: Origin,
    headers: HeaderMap,
    fields: Result<Form<Credentials>, FormRejection>,
) -> Response {
    let site = match Site::check(origin, &headers, true) {
        Ok(site) => site,
        Err(e) => return reject(e),
    };
    let Ok(Form(fields)) = fields else {
        return reject(StatusCode::BAD_REQUEST);
    };
    if !cookie(&headers, site.challenge)
        .is_some_and(|start| form::valid(start, &site.origin, LOGIN, &fields.proof))
    {
        return reject(StatusCode::FORBIDDEN);
    }
    let login = match sessions::authenticate_admin(
        &pool,
        &fields.username,
        fields.password,
        Uuid::new_v4(),
    )
    .await
    {
        Ok(login) => login,
        Err(e) => return denied(e),
    };
    let mut response = Redirect::to(HOME).into_response();
    site.set(&mut response, site.challenge, "", 0);
    site.set(&mut response, site.session, &login.token, 8 * 3600);
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    proof: String,
}

async fn sign_out(
    State(pool): State<PgPool>,
    origin: Origin,
    headers: HeaderMap,
    fields: Result<Form<Proof>, FormRejection>,
) -> Response {
    let site = match Site::check(origin, &headers, true) {
        Ok(site) => site,
        Err(e) => return reject(e),
    };
    let Ok(Form(fields)) = fields else {
        return reject(StatusCode::BAD_REQUEST);
    };
    let Some(token) = cookie(&headers, site.session)
        .filter(|token| form::valid(token, &site.origin, LOGOUT, &fields.proof))
    else {
        return reject(StatusCode::FORBIDDEN);
    };
    if let Err(e) = sessions::logout_admin(&pool, token).await {
        return denied(e);
    }
    let mut response = Redirect::to(LOGIN).into_response();
    site.set(&mut response, site.session, "", 0);
    response
}

async fn page(
    State(pool): State<PgPool>,
    browser: Browser,
    uri: Uri,
    managers: Option<Extension<Managers>>,
    hls: Option<Extension<Hls>>,
) -> Response {
    let data = match overview::load(&pool, browser.session.user_id).await {
        Ok(data) => data,
        Err(e) => return reject(crate::account_status(e)),
    };
    let scanning = managers.as_ref().map(|m| m.scanning()).unwrap_or_default();
    let remuxes = match &hls {
        Some(worker) if uri.path() == HOME => worker.active_remuxes().await,
        _ => Default::default(),
    };
    let worker = match &hls {
        Some(worker) if matches!(uri.path(), HOME | "/admin/server") => {
            if worker.reachable().await {
                view::Worker::Reachable
            } else {
                view::Worker::Unavailable
            }
        }
        _ => view::Worker::Unconfigured,
    };
    let model = view::Dashboard {
        data,
        scanning,
        remuxes,
        worker,
        managers: managers.is_some(),
    };
    Html(model.render(&browser, uri.path())).into_response()
}
