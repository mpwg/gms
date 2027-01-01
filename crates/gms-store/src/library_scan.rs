// SPDX-License-Identifier: AGPL-3.0-or-later

//! Independent, sequential scans of the roots of one library.

use crate::{
    accounts::{self, AccountError},
    scan::{ScanError, scan_root},
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootScan {
    pub root_id: Uuid,
    pub status: RootStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootStatus {
    Scanned,
    Unavailable,
    Stale,
    Invalid,
    Removed,
    Database,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LibraryScanError {
    #[error("administrator access required")]
    Forbidden,
    #[error("library not found")]
    NotFound,
    #[error("library storage unavailable")]
    Database,
}

impl From<AccountError> for LibraryScanError {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::Forbidden => Self::Forbidden,
            _ => Self::Database,
        }
    }
}

impl From<sqlx::Error> for LibraryScanError {
    fn from(_: sqlx::Error) -> Self {
        Self::Database
    }
}

async fn authorized_library(
    pool: &PgPool,
    actor: Uuid,
    library: Uuid,
) -> Result<Transaction<'_, Postgres>, LibraryScanError> {
    let mut tx = accounts::admin_transaction(pool, actor).await?;
    sqlx::query("SELECT id FROM libraries WHERE id=$1 FOR KEY SHARE")
        .bind(library)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(LibraryScanError::NotFound)?;
    Ok(tx)
}

/// Scan in root ID order without holding a connection across filesystem reads.
/// A failed root leaves its last committed snapshot intact. Library removal or
/// lost privileges withhold the report without undoing already published roots.
pub async fn scan_library(
    pool: &PgPool,
    actor: Uuid,
    library: Uuid,
) -> Result<Vec<RootScan>, LibraryScanError> {
    let mut tx = authorized_library(pool, actor, library).await?;
    let roots: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM media_roots WHERE library_id=$1 ORDER BY id")
            .bind(library)
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;

    let mut results = Vec::with_capacity(roots.len());
    for root_id in roots {
        let status = match scan_root(pool, actor, root_id).await {
            Ok(()) => RootStatus::Scanned,
            Err(ScanError::Permission(error)) => return Err(error.into()),
            Err(ScanError::Read(_)) => RootStatus::Unavailable,
            Err(ScanError::Stale) => RootStatus::Stale,
            Err(ScanError::Invalid) => RootStatus::Invalid,
            Err(ScanError::Database(sqlx::Error::RowNotFound)) => RootStatus::Removed,
            Err(ScanError::Database(_)) => RootStatus::Database,
        };
        results.push(RootScan { root_id, status });
    }
    if !results.is_empty() {
        authorized_library(pool, actor, library)
            .await?
            .commit()
            .await?;
    }
    Ok(results)
}
