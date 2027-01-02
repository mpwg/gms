// SPDX-License-Identifier: AGPL-3.0-or-later

//! Account and library authorization shared by API and administration handlers.
//! Actor IDs must come from the authenticated session, never the request body.

use gms_auth::{AuthError, hash_password};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::sessions::Session;

#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("setup has already been completed")]
    AlreadyConfigured,
    #[error("administrator access required")]
    Forbidden,
    #[error("invalid login name or password")]
    Invalid,
    #[error("account name already taken")]
    Duplicate,
    #[error("account not found")]
    NotFound,
    #[error("credential processing unavailable")]
    Credentials(#[from] AuthError),
    #[error("account storage unavailable")]
    Database(#[from] sqlx::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Role {
    Admin,
    User,
}

pub async fn configured(pool: &PgPool) -> Result<bool, AccountError> {
    Ok(sqlx::query_scalar("SELECT configured FROM server_identity")
        .fetch_one(pool)
        .await?)
}

fn account_name(username: &str) -> Result<&str, AccountError> {
    let username = username.trim();
    if username.is_empty() || username.chars().count() > 128 || username.contains('\0') {
        return Err(AccountError::Invalid);
    }
    Ok(username)
}

async fn prepare_password(password: String) -> Result<String, AccountError> {
    if password.is_empty() {
        return Err(AccountError::Invalid);
    }
    Ok(hash_password(password).await?)
}

/// Claim the singleton row in the same transaction that writes both credentials
/// and user. A competing UPDATE rechecks its condition after the winner commits.
pub async fn setup_admin(
    pool: &PgPool,
    username: &str,
    password: String,
) -> Result<Uuid, AccountError> {
    if configured(pool).await? {
        return Err(AccountError::AlreadyConfigured);
    }
    let username = account_name(username)?;
    let hash = prepare_password(password).await?;
    let mut tx = pool.begin().await?;
    let updated = sqlx::query("UPDATE server_identity SET configured = true WHERE NOT configured")
        .execute(&mut *tx)
        .await?;
    if updated.rows_affected() != 1 {
        return Err(AccountError::AlreadyConfigured);
    }
    insert_account(tx, username, Role::Admin, Some(hash)).await
}

fn account_write_error(error: sqlx::Error) -> AccountError {
    match error.as_database_error() {
        Some(e) if e.is_unique_violation() => AccountError::Duplicate,
        Some(e) if e.is_check_violation() => AccountError::Invalid,
        _ => AccountError::Database(error),
    }
}

async fn insert_account(
    mut tx: Transaction<'_, Postgres>,
    username: &str,
    role: Role,
    hash: Option<String>,
) -> Result<Uuid, AccountError> {
    let user = sqlx::query_scalar(
        "INSERT INTO users (username,role,enabled) VALUES ($1,$2,true) RETURNING id",
    )
    .bind(username)
    .bind(role)
    .fetch_one(&mut *tx)
    .await
    .map_err(account_write_error)?;
    if let Some(hash) = hash {
        sqlx::query("INSERT INTO credentials (user_id,password_hash) VALUES ($1,$2)")
            .bind(user)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
    }
    if role == Role::Admin {
        sqlx::query("UPDATE server_identity SET setup_owner=$1")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(user)
}

pub async fn require_admin(pool: &PgPool, actor: Uuid) -> Result<(), AccountError> {
    admin_transaction(pool, actor).await?.commit().await?;
    Ok(())
}

// Keep the authorization valid until the protected mutation commits.
pub(crate) async fn admin_transaction(
    pool: &PgPool,
    actor: Uuid,
) -> Result<Transaction<'_, Postgres>, AccountError> {
    let mut tx = pool.begin().await?;
    let admin =
        sqlx::query("SELECT id FROM users WHERE id=$1 AND role='admin' AND enabled FOR UPDATE")
            .bind(actor)
            .fetch_optional(&mut *tx)
            .await?;
    if admin.is_none() {
        return Err(AccountError::Forbidden);
    }
    Ok(tx)
}

pub async fn create_user(
    pool: &PgPool,
    actor: Uuid,
    username: &str,
    password: String,
) -> Result<Uuid, AccountError> {
    // Reject unauthorized work before hashing. Recheck under lock afterwards.
    require_admin(pool, actor).await?;
    let username = account_name(username)?;
    let hash = prepare_password(password).await?;
    let tx = admin_transaction(pool, actor).await?;
    insert_account(tx, username, Role::User, Some(hash)).await
}

/// Create an enabled user without credentials or library grants. Login requires
/// a password set through activation or direct administrator assignment.
pub async fn create_pending_user(
    pool: &PgPool,
    actor: Uuid,
    username: &str,
) -> Result<Uuid, AccountError> {
    let tx = admin_transaction(pool, actor).await?;
    insert_account(tx, account_name(username)?, Role::User, None).await
}

async fn self_or_admin_transaction(
    pool: &PgPool,
    actor: &Session,
    user: Uuid,
) -> Result<Transaction<'static, Postgres>, AccountError> {
    let mut tx = pool.begin().await?;
    // Two administrators acting on each other must lock both accounts in
    // the same order, before either takes a lock on a session.
    let accounts: Vec<(Uuid, Role, bool)> = sqlx::query_as(
        "SELECT id,role,enabled FROM users WHERE id IN ($1,$2) ORDER BY id FOR UPDATE",
    )
    .bind(actor.user_id)
    .bind(user)
    .fetch_all(&mut *tx)
    .await?;
    if !accounts.iter().any(|&(id, role, enabled)| {
        id == actor.user_id && enabled && (id == user || role == Role::Admin)
    }) {
        return Err(AccountError::Forbidden);
    }
    sqlx::query(
        "SELECT id FROM sessions WHERE id=$1 AND user_id=$2 AND device_id=$3
         AND NOT admin_browser AND revoked_at IS NULL AND expires_at>clock_timestamp() FOR SHARE",
    )
    .bind(actor.id)
    .bind(actor.user_id)
    .bind(actor.device_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AccountError::Forbidden)?;
    if !accounts.iter().any(|(id, _, _)| *id == user) {
        return Err(AccountError::NotFound);
    }
    Ok(tx)
}

/// Update the caller's name and replace their configuration atomically.
/// Administrators may also update other accounts. Omitted parts stay unchanged.
///
/// # Errors
/// Requires a live API session and an existing, authorized target.
/// Rejects empty updates, invalid settings and invalid or duplicate names.
pub async fn update_user(
    pool: &PgPool,
    actor: &Session,
    user: Uuid,
    username: Option<&str>,
    configuration: Option<&crate::user_configuration::Configuration>,
) -> Result<(), AccountError> {
    let mut tx = self_or_admin_transaction(pool, actor, user).await?;
    if username.is_none() && configuration.is_none() {
        return Err(AccountError::Invalid);
    }
    if let Some(username) = username {
        sqlx::query("UPDATE users SET username=$2 WHERE id=$1")
            .bind(user)
            .bind(account_name(username)?)
            .execute(&mut *tx)
            .await
            .map_err(account_write_error)?;
    }
    if let Some(configuration) = configuration {
        configuration.replace(&mut tx, user).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Delete another account and its dependent data. The locked, enabled
/// administrator performing the deletion must remain on the server.
///
/// # Errors
/// Requires a live administrator API session. Rejects self-deletion and
/// unknown accounts.
pub async fn delete_user(pool: &PgPool, actor: &Session, user: Uuid) -> Result<(), AccountError> {
    if actor.user_id == user {
        return Err(AccountError::Forbidden);
    }
    let mut tx = self_or_admin_transaction(pool, actor, user).await?;
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn can_read(pool: &PgPool, user: Uuid, library: Uuid) -> Result<bool, AccountError> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM gms_readable_libraries($1) WHERE id = $2)")
            .bind(user)
            .bind(library)
            .fetch_one(pool)
            .await?,
    )
}

pub async fn set_grant(
    pool: &PgPool,
    actor: Uuid,
    user: Uuid,
    library: Uuid,
    granted: bool,
) -> Result<(), AccountError> {
    let mut tx = admin_transaction(pool, actor).await?;
    let query = if granted {
        sqlx::query(
            "INSERT INTO library_grants(user_id,library_id) VALUES ($1,$2) ON CONFLICT DO NOTHING",
        )
    } else {
        sqlx::query("DELETE FROM library_grants WHERE user_id=$1 AND library_id=$2")
    };
    query.bind(user).bind(library).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn set_role(
    pool: &PgPool,
    actor: Uuid,
    user: Uuid,
    role: Role,
) -> Result<(), AccountError> {
    crate::policy::update(
        pool,
        actor,
        user,
        crate::policy::Update {
            role: Some(role),
            ..Default::default()
        },
    )
    .await
}

/// Explicit grants for the user's Jellyfin policy. Administrator access is
/// represented separately by EnableAllFolders.
pub async fn grants(pool: &PgPool, user: Uuid) -> Result<Vec<Uuid>, AccountError> {
    Ok(sqlx::query_scalar(
        "SELECT library_id FROM library_grants WHERE user_id=$1 ORDER BY library_id",
    )
    .bind(user)
    .fetch_all(pool)
    .await?)
}
