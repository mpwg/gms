// SPDX-License-Identifier: AGPL-3.0-or-later

//! Administrator-issued one-time activation links and local password assignment.

use gms_auth::{AuthError, hash_password, issue_token, token_digest, verify_password};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    accounts::{AccountError, Role, admin_transaction, require_admin},
    sessions::Session,
};

#[derive(Debug, thiserror::Error)]
pub enum ActivationError {
    #[error("invalid activation or password")]
    Invalid,
    #[error("password operation forbidden")]
    Forbidden,
    #[error("active account not found")]
    NotFound,
    #[error("activation unavailable")]
    Unavailable,
}

impl From<sqlx::Error> for ActivationError {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}

impl From<AccountError> for ActivationError {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::Forbidden => Self::Forbidden,
            _ => Self::Unavailable,
        }
    }
}

impl From<AuthError> for ActivationError {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::EmptyPassword => Self::Invalid,
            AuthError::Unavailable => Self::Unavailable,
        }
    }
}

// Serialize changes on the target account before touching its token or credentials.
async fn lock_account(
    db: &mut PgConnection,
    user: Uuid,
    missing: ActivationError,
) -> Result<(), ActivationError> {
    sqlx::query("SELECT id FROM users WHERE id=$1 AND enabled FOR UPDATE")
        .bind(user)
        .fetch_optional(db)
        .await?
        .ok_or(missing)?;
    Ok(())
}

/// Issue or replace a 30-minute activation grant for an enabled account.
/// The actor must come from the authenticated session. Return the secret once.
pub async fn issue(pool: &PgPool, actor: Uuid, user: Uuid) -> Result<String, ActivationError> {
    let mut tx = admin_transaction(pool, actor).await?;
    lock_account(&mut tx, user, ActivationError::NotFound).await?;
    let token = issue_token()?;
    sqlx::query(
        "INSERT INTO activation_tokens(user_id, token_digest, expires_at)
         VALUES ($1, $2, clock_timestamp() + interval '30 minutes')
         ON CONFLICT (user_id) DO UPDATE SET
            token_digest=excluded.token_digest, expires_at=excluded.expires_at",
    )
    .bind(user)
    .bind(token_digest(&token).as_slice())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(token)
}

/// Redeem a link or QR code exactly once. Invalid, replaced and expired
/// tokens all produce the same error, as does a disabled target.
pub async fn redeem(pool: &PgPool, token: &str, password: String) -> Result<(), ActivationError> {
    if token.len() != 64 {
        return Err(ActivationError::Invalid);
    }
    let digest = token_digest(token);
    // Reject invalid grants before hashing. No connection or lock is held
    // during the password work, so recheck the grant under lock afterwards.
    let user = sqlx::query_scalar(
        "SELECT a.user_id FROM activation_tokens a JOIN users u ON u.id=a.user_id
         WHERE a.token_digest=$1 AND a.expires_at>clock_timestamp() AND u.enabled",
    )
    .bind(digest.as_slice())
    .fetch_optional(pool)
    .await?
    .ok_or(ActivationError::Invalid)?;
    let hash = hash_password(password).await?;
    let mut tx = pool.begin().await?;
    lock_account(&mut tx, user, ActivationError::Invalid).await?;
    let consumed = sqlx::query(
        "DELETE FROM activation_tokens
         WHERE user_id=$1 AND token_digest=$2 AND expires_at>clock_timestamp()",
    )
    .bind(user)
    .bind(digest.as_slice())
    .execute(&mut *tx)
    .await?;
    if consumed.rows_affected() != 1 {
        return Err(ActivationError::Invalid);
    }
    set_password(&mut tx, user, hash, None).await?;
    tx.commit().await?;
    Ok(())
}

// The account lock conflicts with the final FOR SHARE credential check in
// sessions::authenticate. Revoke every earlier login except the API session
// that proved knowledge of the current password during a self-change.
async fn set_password(
    db: &mut PgConnection,
    user: Uuid,
    hash: String,
    retained_session: Option<Uuid>,
) -> Result<(), ActivationError> {
    sqlx::query(
        "INSERT INTO credentials(user_id, password_hash) VALUES ($1,$2)
         ON CONFLICT (user_id) DO UPDATE SET password_hash=excluded.password_hash",
    )
    .bind(user)
    .bind(hash)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE sessions SET revoked_at=clock_timestamp()
         WHERE user_id=$1 AND revoked_at IS NULL AND id IS DISTINCT FROM $2",
    )
    .bind(user)
    .bind(retained_session)
    .execute(db)
    .await?;
    Ok(())
}

// A pending account has no credential. Distinguish it from a missing target
// only after checking that the API session still belongs to the caller.
async fn password_snapshot(
    db: &mut PgConnection,
    actor: &Session,
    target: Uuid,
) -> Result<Option<String>, ActivationError> {
    let (user, hash): (Option<Uuid>, Option<String>) = sqlx::query_as(
        "SELECT t.id, c.password_hash
         FROM sessions s JOIN users a ON a.id=s.user_id
         LEFT JOIN users t ON t.id=$5 AND t.enabled
         LEFT JOIN credentials c ON c.user_id=t.id
         WHERE s.id=$1 AND a.id=$2 AND a.role=$3 AND a.enabled AND s.device_id=$4
           AND NOT s.admin_browser AND s.revoked_at IS NULL AND s.expires_at>clock_timestamp()",
    )
    .bind(actor.id)
    .bind(actor.user_id)
    .bind(actor.role)
    .bind(actor.device_id)
    .bind(target)
    .fetch_optional(db)
    .await?
    .ok_or(ActivationError::Forbidden)?;
    user.ok_or(ActivationError::NotFound)?;
    Ok(hash)
}

/// Change a local password from an authenticated API session. Administrators
/// may omit the current password only when setting another user's password.
/// A self-change keeps the requesting session and revokes all other logins.
pub async fn change_password(
    pool: &PgPool,
    actor: &Session,
    target: Uuid,
    current: Option<String>,
    new_password: String,
) -> Result<(), ActivationError> {
    if actor.user_id != target && actor.role != Role::Admin {
        return Err(ActivationError::Forbidden);
    }
    let previous = password_snapshot(&mut *pool.acquire().await?, actor, target).await?;
    let retained_session = if actor.user_id == target {
        let current = current.ok_or(ActivationError::Forbidden)?;
        if !verify_password(current, previous.clone()).await? {
            return Err(ActivationError::Forbidden);
        }
        Some(actor.id)
    } else {
        None
    };
    let hash = hash_password(new_password).await?;

    // Keep both Argon2 jobs outside the transaction. Lock accounts in a
    // stable order even if two administrators change each other's passwords.
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT id FROM users WHERE id IN ($1,$2) ORDER BY id FOR UPDATE")
        .bind(actor.user_id)
        .bind(target)
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT user_id FROM credentials WHERE user_id=$1 FOR UPDATE")
        .bind(target)
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT id FROM sessions WHERE id=$1 FOR UPDATE")
        .bind(actor.id)
        .execute(&mut *tx)
        .await?;
    // A concurrent logout, demotion or password change may have completed
    // during hashing or a lock wait. Check expiry against the clock now.
    if password_snapshot(&mut tx, actor, target).await? != previous {
        return Err(ActivationError::Forbidden);
    }
    set_password_and_revoke_grant(&mut tx, target, hash, retained_session).await?;
    tx.commit().await?;
    Ok(())
}

/// Directly set a password and invalidate any grant for the target account.
/// The actor must come from the authenticated session.
pub async fn assign(
    pool: &PgPool,
    actor: Uuid,
    user: Uuid,
    password: String,
) -> Result<(), ActivationError> {
    require_admin(pool, actor).await?;
    let hash = hash_password(password).await?;
    let mut tx = admin_transaction(pool, actor).await?;
    lock_account(&mut tx, user, ActivationError::NotFound).await?;
    set_password_and_revoke_grant(&mut tx, user, hash, None).await?;
    tx.commit().await?;
    Ok(())
}

async fn set_password_and_revoke_grant(
    db: &mut PgConnection,
    user: Uuid,
    hash: String,
    retained_session: Option<Uuid>,
) -> Result<(), ActivationError> {
    sqlx::query("DELETE FROM activation_tokens WHERE user_id=$1")
        .bind(user)
        .execute(&mut *db)
        .await?;
    set_password(db, user, hash, retained_session).await
}
