// SPDX-License-Identifier: AGPL-3.0-or-later

//! Centralize origin, cookie, session and action checks for HTML forms.

use super::{LOGIN, Site, cookie, denied, reject};
use axum::{
    Extension, Form,
    extract::{FromRequest, FromRequestParts, Request},
    http::{Method, StatusCode, request::Parts},
    response::{IntoResponse, Redirect, Response},
};
use gms_auth::form;
use gms_store::sessions::{self, Session, SessionError};
use serde::de::DeserializeOwned;
use sqlx::PgPool;
use zeroize::Zeroizing;

pub(super) struct Browser {
    pub session: Session,
    pub origin: String,
    token: Zeroizing<String>,
}

impl Browser {
    pub fn proof(&self, path: &str) -> String {
        form::proof(&self.token, &self.origin, path)
    }

    pub fn start_form(&self, path: &str) -> String {
        let proof = self.proof(path);
        format!(
            r#"<form method="post" action="{path}"><input type="hidden" name="proof" value="{proof}">"#
        )
    }
}

impl FromRequestParts<PgPool> for Browser {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> Result<Self, Response> {
        let post = parts.method == Method::POST;
        let origin = parts.extensions.get().cloned().map(Extension);
        let site = Site::check(origin, &parts.headers, post).map_err(reject)?;
        let unauthorized = || {
            if post {
                reject(StatusCode::FORBIDDEN)
            } else {
                Redirect::to(LOGIN).into_response()
            }
        };
        let token = cookie(&parts.headers, site.session).ok_or_else(unauthorized)?;
        let session = sessions::resolve_admin(pool, token)
            .await
            .map_err(|e| match e {
                SessionError::Unauthorized => unauthorized(),
                other => denied(other),
            })?;
        Ok(Self {
            session,
            origin: site.origin,
            token: Zeroizing::new(token.to_owned()),
        })
    }
}

pub(super) trait Signed {
    fn proof(&self) -> &str;
}

/// The handler never sees a decoded mutation without a valid form proof.
pub(super) struct Change<T>(pub Browser, pub T);

impl<T: Signed + DeserializeOwned + Send> FromRequest<PgPool> for Change<T> {
    type Rejection = Response;
    async fn from_request(req: Request, pool: &PgPool) -> Result<Self, Response> {
        let (mut parts, body) = req.into_parts();
        if parts.method != Method::POST {
            return Err(reject(StatusCode::METHOD_NOT_ALLOWED));
        }
        let request = Request::from_parts(parts.clone(), body);
        let Form(values) = Form::<T>::from_request(request, pool)
            .await
            .map_err(|_| reject(StatusCode::BAD_REQUEST))?;
        let browser = Browser::from_request_parts(&mut parts, pool).await?;
        if !form::valid(
            &browser.token,
            &browser.origin,
            parts.uri.path(),
            values.proof(),
        ) {
            return Err(reject(StatusCode::FORBIDDEN));
        }
        Ok(Self(browser, values))
    }
}

macro_rules! signed_form {
    ($name:ident { $($field:ident : $ty:ty),* $(,)? }) => {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct $name { proof:String, $($field:$ty,)* }
        impl super::browser::Signed for $name {
            fn proof(&self)->&str{&self.proof}
        }
    };
}
