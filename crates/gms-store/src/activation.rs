// SPDX-License-Identifier: AGPL-3.0-or-later

//! Administrator-issued one-time activation links and local password assignment.

use gms_auth::{AuthError, hash_password, issue_token, token_digest};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::accounts::{AccountError, admin_transaction, require_admin};

#[derive(Debug, thiserror::Error)]
pub enum ActivationError {
    #[error("invalid activation or password")]
    Invalid,
    #[error("administrator access required")]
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
    set_password(&mut tx, user, hash).await?;
    tx.commit().await?;
    Ok(())
}

// The account lock conflicts with the final FOR SHARE credential check in
// sessions::authenticate. Any earlier login is included in this revocation.
async fn set_password(
    db: &mut PgConnection,
    user: Uuid,
    hash: String,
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
        "UPDATE sessions SET revoked_at=clock_timestamp() WHERE user_id=$1 AND revoked_at IS NULL",
    )
    .bind(user)
    .execute(db)
    .await?;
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
    sqlx::query("DELETE FROM activation_tokens WHERE user_id=$1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    set_password(&mut tx, user, hash).await?;
    tx.commit().await?;
    Ok(())
}
