// SPDX-License-Identifier: AGPL-3.0-or-later

//! Manual item artwork selected by an administrator.

use axum::{
    extract::{Path, Request, State, rejection::PathRejection},
    http::{Method, StatusCode},
    response::Result as HttpResult,
};
use gms_store::{artwork, browse};
use sqlx::PgPool;

use crate::{
    admin::Admin,
    artwork_admin, authorization,
    image_upload::{self, Transfer},
    sessions,
};

pub(super) async fn change(
    Admin(actor): Admin,
    State(pool): State<PgPool>,
    path: Result<Path<super::ImagePath>, PathRejection>,
    request: Request,
) -> HttpResult<StatusCode> {
    let Path(path) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let (item, kind) = super::target(&path)?;
    for (name, value) in
        url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
    {
        if name.eq_ignore_ascii_case("imageIndex") {
            super::check_index(&value)?;
        }
    }
    browse::detail(&pool, actor, item)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;

    if request.method() == Method::DELETE {
        artwork::unlock(&pool, actor, item, kind)
            .await
            .map_err(artwork_admin::status)?;
    } else {
        let auth = authorization::parse(request.headers())?;
        let data = image_upload::artwork(request, Transfer::Base64).await?;
        // A slow upload may outlive the session. The store also rechecks
        // the administrator role under lock when saving the image.
        sessions::from_credentials(&pool, &auth).await?;
        artwork::select(&pool, actor, item, kind, &data)
            .await
            .map_err(artwork_admin::status)?;
    }
    Ok(StatusCode::NO_CONTENT)
}
