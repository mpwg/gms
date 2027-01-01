// SPDX-License-Identifier: AGPL-3.0-or-later

//! One-time activation links and password assignment for local accounts.

mod qr;

use axum::{
    Extension, Form, Router,
    extract::{Path, State, rejection::FormRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::map_response,
    response::{Html, Response},
    routing::{get, post},
};
use gms_store::{
    accounts::Role,
    activation::{self, ActivationError},
};
use serde::Deserialize;
use sqlx::PgPool;
use std::str::FromStr;
use url::Url;
use uuid::Uuid;

use crate::{ApiResult, sessions};

/// Trusted, canonical origin for links that carry account secrets.
/// A request's Host and forwarding headers are never used.
#[derive(Clone, Debug)]
pub struct PublicOrigin(String);

impl PublicOrigin {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for PublicOrigin {
    type Err = &'static str;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        const INVALID: &str =
            "GMS_PUBLIC_ORIGIN must be a canonical HTTPS origin or loopback HTTP origin";
        let url = Url::parse(value).map_err(|_| INVALID)?;
        let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        let origin = url.origin().ascii_serialization();
        if !(url.scheme() == "https" || (url.scheme() == "http" && local))
            || value.strip_suffix('/').unwrap_or(value) != origin
            || !origin
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:[]/".contains(&b))
            || origin.len() > 320
        {
            return Err(INVALID);
        }
        Ok(Self(origin))
    }
}

pub fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Admin/Users/{userId}/Activation", post(issue))
        .route("/Admin/Users/{userId}/Password", post(assign))
        .route("/activate/{token}", get(form).post(redeem))
        .route_layer(map_response(private))
}

pub(super) async fn private(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("no-referrer"));
    headers.insert(header::CONTENT_SECURITY_POLICY,HeaderValue::from_static(
        "default-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'; style-src 'unsafe-inline'"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

pub(super) fn status(error: ActivationError) -> StatusCode {
    match error {
        ActivationError::Invalid => StatusCode::BAD_REQUEST,
        ActivationError::Forbidden => StatusCode::FORBIDDEN,
        ActivationError::NotFound => StatusCode::NOT_FOUND,
        ActivationError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn administrator(pool: &PgPool, headers: &HeaderMap) -> ApiResult<Uuid> {
    let session = sessions::current(pool, headers).await?;
    if session.role != Role::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(session.user_id)
}

async fn issue(
    State(pool): State<PgPool>,
    Path(user): Path<Uuid>,
    headers: HeaderMap,
    origin: Option<Extension<PublicOrigin>>,
) -> ApiResult<Html<String>> {
    let actor = administrator(&pool, &headers).await?;
    let Extension(PublicOrigin(origin)) = origin.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let token = activation::issue(&pool, actor, user)
        .await
        .map_err(status)?;
    Ok(page("Account activation", &invitation(&origin, &token)?))
}

pub(super) fn invitation(origin: &str, token: &str) -> ApiResult<String> {
    // Both values have restricted alphabets. Never interpolate user input here.
    let url = format!("{origin}/activate/{token}");
    let image = qr::render(&url).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(format!(
        r#"<p>Share this link or scan the code. Both expire in 30 minutes or after the first successful password change.</p>
        <div role="img" aria-label="Scan to set your password">{image}</div>
        <a href="{url}">{url}</a>"#
    ))
}

#[derive(Deserialize)]
struct Password {
    password: String,
    confirm: String,
}

type Submission = Result<Form<Password>, FormRejection>;

fn confirmed(input: Submission) -> ApiResult<String> {
    let Form(password) = input.map_err(|_| StatusCode::BAD_REQUEST)?;
    if password.password.is_empty() || password.password != password.confirm {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(password.password)
}

async fn assign(
    State(pool): State<PgPool>,
    Path(user): Path<Uuid>,
    headers: HeaderMap,
    input: Submission,
) -> ApiResult<StatusCode> {
    let actor = administrator(&pool, &headers).await?;
    activation::assign(&pool, actor, user, confirmed(input)?)
        .await
        .map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn form() -> Html<String> {
    page("Set your password", FORM)
}

async fn redeem(
    State(pool): State<PgPool>,
    Path(token): Path<String>,
    input: Submission,
) -> ApiResult<(StatusCode, Html<String>)> {
    let Ok(password) = confirmed(input) else {
        return Ok((StatusCode::BAD_REQUEST, page("Passwords must match", FORM)));
    };
    match activation::redeem(&pool, &token, password).await {
        Ok(()) => Ok((
            StatusCode::OK,
            page(
                "Password set",
                "<p>Close this page and sign in with your media app.</p>",
            ),
        )),
        Err(ActivationError::Invalid) => Ok((
            StatusCode::BAD_REQUEST,
            page(
                "Link unavailable",
                "<p>Ask your administrator for a new activation link.</p>",
            ),
        )),
        Err(error) => Err(status(error)),
    }
}

const FORM: &str = r#"<form method="post">
    <label>New password<input type="password" name="password" autocomplete="new-password" required></label>
    <label>Confirm password<input type="password" name="confirm" autocomplete="new-password" required></label>
    <button>Set password</button>
</form>"#;

pub(super) fn page(title: &str, content: &str) -> Html<String> {
    Html(format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} · Géhri Media Server</title>
<style>
*{{box-sizing:border-box}}body{{margin:0;background:#f8f6ef;color:#192f2c;font:1rem/1.5 "Avenir Next","Segoe UI",sans-serif}}
main{{max-width:31rem;margin:clamp(2rem,14vh,10rem) auto;padding:0 1.5rem}}
header{{border-top:5px solid #ca5029;padding-top:.7rem;font-size:.85rem;font-weight:700;letter-spacing:.03em}}
h1{{font:normal clamp(2.15rem,8vw,3rem)/1.08 Georgia,serif;letter-spacing:-.04em;margin:3rem 0 1.4rem}}
label{{display:block;margin:1.2rem 0;font-weight:600}}input,button{{display:block;width:100%;font:inherit;padding:.75rem;border-radius:.25rem}}
input{{border:1px solid #6c7874;background:white;margin-top:.35rem}}button{{border:0;background:#173f39;color:white;font-weight:700;cursor:pointer}}
button:hover{{background:#205b51}}:focus-visible{{outline:3px solid #bc4b24;outline-offset:3px}}
bdi{{overflow-wrap:anywhere}}a{{color:#17504a;overflow-wrap:anywhere}}svg{{display:block;margin:1.5rem auto;max-width:100%;height:auto}}
</style></head>
<body><main><header>Géhri Media Server</header><h1>{title}</h1>{content}</main></body></html>"#
    ))
}
