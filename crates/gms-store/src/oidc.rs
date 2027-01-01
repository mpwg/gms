// SPDX-License-Identifier: AGPL-3.0-or-later

//! Explicit links between verified OpenID Connect identities and local accounts.

use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    accounts::Role,
    quick_connect::{self, Approval, QuickError},
    sessions::{self, Device, Login, SessionError},
};

/// The caller must take both claims from a verified ID token issued
/// by the configured provider, never from client-supplied profile fields.
#[derive(Clone, Copy)]
pub struct Identity<'a> {
    pub issuer: &'a str,
    pub subject: &'a str,
}

impl Identity<'_> {
    fn validate(self) -> Result<(), SessionError> {
        if !(1..=2048).contains(&self.issuer.len())
            || self.issuer.contains('\0')
            || !(1..=255).contains(&self.subject.len())
            || !self.subject.is_ascii()
            || self.subject.contains('\0')
        {
            return Err(SessionError::Unauthorized);
        }
        Ok(())
    }
}

/// Confirm the local password on every attempt. Only an exact repeat can
/// reuse an existing link. This operation never issues a session.
pub async fn link(
    pool: &PgPool,
    identity: Identity<'_>,
    username: &str,
    password: String,
) -> Result<Uuid, SessionError> {
    identity.validate()?;
    let (mut tx, account) = sessions::password_transaction(pool, username, password).await?;
    let inserted = sqlx::query(
        "INSERT INTO oidc_identities (issuer, subject, user_id)
         VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
    )
    .bind(identity.issuer)
    .bind(identity.subject)
    .bind(account.user_id)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        // A separate statement can see a competing insert that committed
        // while we waited on either unique index.
        sqlx::query(
            "SELECT FROM oidc_identities
             WHERE issuer=$1 AND subject=$2 AND user_id=$3 FOR SHARE",
        )
        .bind(identity.issuer)
        .bind(identity.subject)
        .bind(account.user_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(SessionError::Forbidden)?;
    }
    tx.commit().await?;
    Ok(account.user_id)
}

/// Issue a device-bound API session only for a previously confirmed pair.
/// Keep the binding, account and local password locked through issuance.
pub async fn authenticate(
    pool: &PgPool,
    identity: Identity<'_>,
    device: Device<'_>,
) -> Result<Login, SessionError> {
    device.validate()?;
    identity.validate()?;
    let mut tx = pool.begin().await?;
    let (user, name, role, enabled): (Uuid, String, Role, bool) = sqlx::query_as(
        "SELECT u.id, u.username, u.role, u.enabled
         FROM users u JOIN credentials c ON c.user_id=u.id
         JOIN oidc_identities i ON i.user_id=u.id
         WHERE i.issuer=$1 AND i.subject=$2 FOR SHARE",
    )
    .bind(identity.issuer)
    .bind(identity.subject)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(SessionError::Unauthorized)?;
    if !enabled {
        return Err(SessionError::Forbidden);
    }
    let login = sessions::issue_login(&mut tx, user, name, role, device).await?;
    tx.commit().await?;
    Ok(login)
}

/// Approve a Quick Connect code after explicit confirmation by the verified
/// identity. Only the requesting device can exchange it for an API session.
pub async fn authorize_device(
    pool: &PgPool,
    identity: Identity<'_>,
    code: &str,
) -> Result<(), QuickError> {
    identity.validate().map_err(|_| QuickError::Forbidden)?;
    let mut tx = pool.begin().await?;
    let (user, link): (Uuid, Uuid) = sqlx::query_as(
        "SELECT u.id, i.id FROM users u JOIN credentials c ON c.user_id=u.id
         JOIN oidc_identities i ON i.user_id=u.id
         WHERE i.issuer=$1 AND i.subject=$2 AND u.enabled
         FOR UPDATE OF u FOR SHARE OF c, i",
    )
    .bind(identity.issuer)
    .bind(identity.subject)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(QuickError::Forbidden)?;
    quick_connect::approve(tx, user, Approval::Oidc(link), code).await
}
