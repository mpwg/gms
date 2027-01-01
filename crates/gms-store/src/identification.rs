// SPDX-License-Identifier: AGPL-3.0-or-later

//! Identify a scanned movie or episode without guessing across libraries.

mod evidence;
mod location;

use crate::{
    accounts::{self, AccountError},
    catalog, managed,
};
use gms_arr::identify::{self, Decision};
pub use gms_arr::identify::{Evidence, Hint, ReviewReason};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Assigned {
        item: Uuid,
        edition: Uuid,
        evidence: Evidence,
    },
    Review {
        reason: ReviewReason,
        hints: Vec<Hint<Uuid>>,
        incomplete: bool,
        sidecar: Option<crate::sidecars::Error>,
    },
    Managed {
        items: Vec<Uuid>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("administrator access required")]
    Forbidden,
    #[error("invalid evidence or file")]
    Invalid,
    #[error("file changed after scan")]
    Stale,
    #[error("assignment conflicts with an existing link")]
    Conflict,
    #[error("catalog storage unavailable")]
    Database,
}

impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Database
    }
}

impl From<AccountError> for Error {
    fn from(value: AccountError) -> Self {
        match value {
            AccountError::Forbidden => Self::Forbidden,
            _ => Self::Database,
        }
    }
}

/// Read the current evidence and publish a link only when it is unambiguous.
pub async fn resolve(pool: &PgPool, actor: Uuid, file: Uuid) -> Result<Outcome, Error> {
    apply(pool, actor, file, None).await
}

/// Confirm only an item proposed by the current evidence for this file.
/// The server rechecks the file and candidate set before committing.
pub async fn confirm(pool: &PgPool, actor: Uuid, file: Uuid, item: Uuid) -> Result<Outcome, Error> {
    apply(pool, actor, file, Some(item)).await
}

/// Register a previous Plex match from an importer. Multiple candidates
/// are retained so unrelated Plex records cannot silently replace a link.
pub async fn record_plex(pool: &PgPool, actor: Uuid, file: Uuid, item: Uuid) -> Result<(), Error> {
    let mut tx = accounts::admin_transaction(pool, actor).await?;
    let found = sqlx::query_scalar::<_, bool>(
        "WITH candidate AS (
            SELECT f.library_id,f.id AS file_id,i.id AS item_id,i.kind
            FROM media_files f JOIN items i ON i.library_id=f.library_id
            WHERE f.id=$1 AND f.available AND f.fs_device IS NOT NULL
              AND i.id=$2 AND i.kind IN ('movie','episode') FOR SHARE OF f,i
        ), saved AS (
            INSERT INTO plex_file_hints SELECT * FROM candidate ON CONFLICT DO NOTHING
        ) SELECT EXISTS(SELECT FROM candidate)",
    )
    .bind(file)
    .bind(item)
    .fetch_one(&mut *tx)
    .await?;
    if !found {
        return Err(Error::Invalid);
    }
    tx.commit().await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Previous {
    item_id: Uuid,
    edition_id: Uuid,
    confirmed: bool,
}

async fn apply(
    pool: &PgPool,
    actor: Uuid,
    file: Uuid,
    selection: Option<Uuid>,
) -> Result<Outcome, Error> {
    accounts::require_admin(pool, actor).await?;
    let source = location::load(&mut *pool.acquire().await?, file).await?;
    let documents = location::read(&source).await?;
    let mut tx = accounts::admin_transaction(pool, actor).await?;
    let db = &mut *tx;
    // Use the scanner's root-before-file order and reject a scan that
    // published a new location while the sidecars were being read.
    sqlx::query("SELECT id FROM media_roots WHERE id=$1 FOR NO KEY UPDATE")
        .bind(source.root_id)
        .execute(&mut *db)
        .await?;
    sqlx::query("SELECT id FROM media_files WHERE id=$1 FOR UPDATE")
        .bind(file)
        .execute(&mut *db)
        .await?;
    match location::load(db, file).await {
        Ok(current) if current == source => {}
        Ok(_) | Err(Error::Invalid) => return Err(Error::Stale),
        Err(error) => return Err(error),
    }
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM managed_file_history WHERE file_id=$1)",
    )
    .bind(file)
    .fetch_one(&mut *db)
    .await?
    {
        if selection.is_some() {
            return Err(Error::Conflict);
        }
        let items = sqlx::query_scalar(
            "SELECT DISTINCT item_id FROM managed_sources WHERE file_id=$1 ORDER BY item_id",
        )
        .bind(file)
        .fetch_all(&mut *db)
        .await?;
        tx.commit().await?;
        return Ok(Outcome::Managed { items });
    }
    let old: Option<Previous> = sqlx::query_as(
        "SELECT e.item_id,u.edition_id,u.confirmed FROM unmanaged_assignments u
            JOIN editions e ON e.id=u.edition_id WHERE u.file_id=$1",
    )
    .bind(file)
    .fetch_optional(&mut *db)
    .await?;
    // A hand-linked cut outside this workflow must not be overwritten.
    let another_cut = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM gms_active_files
           WHERE file_id=$1 AND edition_id IS DISTINCT FROM $2)",
    )
    .bind(file)
    .bind(old.as_ref().map(|p| p.edition_id))
    .fetch_one(&mut *db)
    .await?;
    if another_cut {
        return Err(Error::Conflict);
    }
    let sidecar = documents.issue;
    let mut candidates = evidence::collect(db, file, &source, documents).await?;
    let prior = old.as_ref().map(|p| p.item_id);
    let manual = selection.or_else(|| old.as_ref().filter(|p| p.confirmed).map(|p| p.item_id));
    if let Some(item) = manual {
        if selection.is_some() && !candidates.hints.iter().any(|h| h.candidate == item) {
            return Err(Error::Invalid);
        }
        candidates.hints.push(Hint {
            candidate: item,
            evidence: Evidence::Manual,
        });
    }
    let decision = if candidates.incomplete && manual.is_none() {
        candidates.hints.sort_unstable();
        candidates.hints.dedup();
        Decision::Review {
            reason: ReviewReason::Missing,
            hints: candidates.hints,
        }
    } else {
        identify::decide(prior, &candidates.hints)
    };
    let outcome = match decision {
        Decision::Review { reason, hints } => {
            if let Some(previous) = old {
                retire(db, file, previous.edition_id).await?;
            }
            Outcome::Review {
                reason,
                hints,
                incomplete: candidates.incomplete,
                sidecar,
            }
        }
        Decision::Assign {
            candidate: item,
            evidence,
            ..
        } => {
            let edition = catalog::edition(db, item, &format!("Source {}", file.simple())).await?;
            if let Some(previous) = old
                && previous.edition_id != edition
            {
                retire(db, file, previous.edition_id).await?;
            }
            managed::activate(db, edition, file)
                .await
                .map_err(|_| Error::Database)?;
            sqlx::query(
                "INSERT INTO unmanaged_assignments(file_id,edition_id,confirmed) VALUES($1,$2,$3)
                 ON CONFLICT(file_id) DO UPDATE
                   SET edition_id=excluded.edition_id,confirmed=excluded.confirmed",
            )
            .bind(file)
            .bind(edition)
            .bind(evidence == Evidence::Manual)
            .execute(db)
            .await?;
            Outcome::Assigned {
                item,
                edition,
                evidence,
            }
        }
    };
    tx.commit().await?;
    Ok(outcome)
}

async fn retire(db: &mut PgConnection, file: Uuid, edition: Uuid) -> Result<(), Error> {
    sqlx::query(
        "UPDATE edition_files SET retired=true WHERE file_id=$1 AND edition_id=$2 AND NOT retired",
    )
    .bind(file)
    .bind(edition)
    .execute(db)
    .await?;
    Ok(())
}

/// One file evaluated in a bounded administrative identification pass.
#[derive(Debug)]
pub struct Entry {
    pub file_id: Uuid,
    pub library_id: Uuid,
    pub relative_path: String,
    pub result: Result<Outcome, Error>,
    pub names: BTreeMap<Uuid, String>,
}

#[derive(Debug)]
pub struct Page {
    pub items: Vec<Entry>,
    pub next: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct Pending {
    file_id: Uuid,
    library_id: Uuid,
    relative_path: String,
}

/// Recheck a bounded page of files, including earlier decisions. Exclude
/// service-owned sources and cuts assigned directly by another importer.
/// File errors are independent. Each successful assignment commits on its own.
pub async fn page(
    pool: &PgPool,
    actor: Uuid,
    after: Option<Uuid>,
    limit: u32,
) -> Result<Page, Error> {
    let mut tx = accounts::admin_transaction(pool, actor).await?;
    if !(1..=100).contains(&limit) {
        return Err(Error::Invalid);
    }
    let mut pending = sqlx::query_as::<_, Pending>(
        "SELECT f.id AS file_id,f.library_id,f.relative_path FROM media_files f
            JOIN media_roots r ON r.id=f.root_id
         WHERE f.available AND f.fs_device IS NOT NULL AND r.fs_device IS NOT NULL
           AND r.scan_generation>0 AND ($1::uuid IS NULL OR f.id>$1)
           AND NOT EXISTS(SELECT FROM managed_file_history h WHERE h.file_id=f.id)
           AND NOT EXISTS(SELECT FROM gms_active_files a
               WHERE a.file_id=f.id AND NOT EXISTS (
                 SELECT FROM unmanaged_assignments u
                 WHERE u.file_id=f.id AND u.edition_id=a.edition_id))
         ORDER BY f.id LIMIT $2",
    )
    .bind(after)
    .bind(i64::from(limit) + 1)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let next = if pending.len() > limit as usize {
        pending.pop();
        pending.last().map(|row| row.file_id)
    } else {
        None
    };
    let mut items = Vec::with_capacity(pending.len());
    for row in pending {
        let result = resolve(pool, actor, row.file_id).await;
        let names = match &result {
            Ok(Outcome::Review { hints, .. }) if !hints.is_empty() => {
                let ids: Vec<_> = hints.iter().map(|h| h.candidate).collect();
                sqlx::query_as::<_, (Uuid, String)>(
                    "SELECT id,name FROM items WHERE library_id=$1 AND id=ANY($2)",
                )
                .bind(row.library_id)
                .bind(ids)
                .fetch_all(pool)
                .await?
                .into_iter()
                .collect()
            }
            Err(error @ (Error::Forbidden | Error::Database)) => return Err(*error),
            _ => BTreeMap::new(),
        };
        items.push(Entry {
            file_id: row.file_id,
            library_id: row.library_id,
            relative_path: row.relative_path,
            result,
            names,
        });
    }
    accounts::require_admin(pool, actor).await?;
    Ok(Page { items, next })
}
