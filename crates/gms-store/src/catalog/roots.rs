// SPDX-License-Identifier: AGPL-3.0-or-later

//! Administrator-initiated changes to existing physical media roots.

use crate::accounts::{self, AccountError};
use sqlx::PgPool;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RootError {
    #[error("administrator access required")]
    Forbidden,
    #[error("media root not found")]
    NotFound,
    #[error("invalid or inaccessible media directory")]
    Invalid,
    #[error("directory overlaps a registered media root")]
    Overlap,
    #[error("media root changed since it was read")]
    Stale,
    #[error("catalog storage unavailable")]
    Database,
}

impl From<AccountError> for RootError {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::Forbidden => Self::Forbidden,
            _ => Self::Database,
        }
    }
}

impl From<sqlx::Error> for RootError {
    fn from(_: sqlx::Error) -> Self {
        Self::Database
    }
}

#[derive(sqlx::FromRow)]
struct Root {
    path: String,
    scan_generation: i64,
    fs_device: Option<i64>,
    fs_inode: Option<i64>,
}

/// Change one library root within the server's approved media tree.
/// The caller checks its deployment-specific boundary. The generation must
/// match the form the administrator saw. Run a fresh scan after a change.
pub async fn change_root(
    pool: &PgPool,
    actor: Uuid,
    library: Uuid,
    root: Uuid,
    expected_generation: i64,
    path: &str,
) -> Result<(), RootError> {
    // Authorize before probing the filesystem, then recheck in the write
    // transaction. No database connection is held across filesystem I/O.
    accounts::require_admin(pool, actor).await?;
    gms_arr::paths::validate_directory(path).map_err(|_| RootError::Invalid)?;
    let directory = PathBuf::from(path);
    let (device, inode) = tokio::task::spawn_blocking(move || gms_files::root_key(&directory))
        .await
        .map_err(|_| RootError::Database)?
        .map_err(|_| RootError::Invalid)?;
    let identity = (device as i64, inode as i64);

    let mut tx = accounts::admin_transaction(pool, actor).await?;
    // Match managed imports' instance-before-root order. Include instances
    // still adding their first mapping in this library.
    sqlx::query("SELECT id FROM managed_instances WHERE library_id=$1 ORDER BY id FOR UPDATE")
        .bind(library)
        .execute(&mut *tx)
        .await?;
    // A row lock alone cannot prevent concurrent edits of *different*
    // libraries from publishing a parent and its child as separate roots.
    sqlx::query("LOCK TABLE media_roots IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    let current: Root = sqlx::query_as(
        "SELECT path,scan_generation,fs_device,fs_inode FROM media_roots
         WHERE id=$1 AND library_id=$2 FOR UPDATE",
    )
    .bind(root)
    .bind(library)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(RootError::NotFound)?;
    let previous = current.fs_device.zip(current.fs_inode);
    if current.scan_generation != expected_generation
        || (current.path == path && previous.is_some_and(|key| key != identity))
    {
        return Err(RootError::Stale);
    }
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM media_roots WHERE id<>$1 AND
           (path=$2 OR starts_with(path,$2 || '/') OR starts_with($2,path || '/')
            OR (fs_device=$3 AND fs_inode=$4)))",
    )
    .bind(root)
    .bind(path)
    .bind(identity.0)
    .bind(identity.1)
    .fetch_one(&mut *tx)
    .await?
    {
        return Err(RootError::Overlap);
    }
    if current.path == path {
        return Ok(tx.commit().await?);
    }
    sqlx::query(
        "UPDATE media_roots SET path=$2, fs_device=$3, fs_inode=$4,
            scan_generation=scan_generation+1 WHERE id=$1",
    )
    .bind(root)
    .bind(path)
    .bind(identity.0)
    .bind(identity.1)
    .execute(&mut *tx)
    .await?;

    // The scanner matches historical stamps even for unavailable files.
    // Keep that ability for a renamed directory only. In both cases hide
    // old paths until a fresh scan and preserve all editions and history.
    let invalidate = if previous == Some(identity) {
        "UPDATE media_files SET available=false WHERE root_id=$1 AND available"
    } else {
        "UPDATE media_files SET available=false, needs_review=true,
            fs_device=NULL,fs_inode=NULL,byte_length=NULL,modified_ns=NULL
         WHERE root_id=$1"
    };
    sqlx::query(invalidate).bind(root).execute(&mut *tx).await?;
    sqlx::query(
        "UPDATE managed_instances SET revision=revision+1
         WHERE id IN (SELECT instance_id FROM managed_roots WHERE root_id=$1)",
    )
    .bind(root)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
