// SPDX-License-Identifier: AGPL-3.0-or-later

//! Durable migration requests and immutable reports. No connection to a source.

use crate::{
    accounts::{self, AccountError},
    browse,
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

mod publish;
pub use publish::publish;

pub const PAGE_SIZE: i64 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("administrator access required")]
    Forbidden,
    #[error("migration not found")]
    NotFound,
    #[error("invalid migration data")]
    Invalid,
    #[error("the current migration run has changed")]
    Stale,
    #[error("the migration cannot proceed")]
    Blocked,
    #[error("migration storage unavailable")]
    Database,
}

impl From<AccountError> for Error {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::Forbidden => Self::Forbidden,
            _ => Self::Database,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        match error.as_database_error() {
            Some(e) if e.is_check_violation() || e.is_unique_violation() => Self::Invalid,
            _ => Self::Database,
        }
    }
}

/// An opaque identity and a display label. Names need not be unique.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Source {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum State {
    Queued,
    Blocked,
    Ready,
    FinalQueued,
}

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Report {
    pub id: Uuid,
    pub state: State,
    pub final_job: Option<Uuid>,
    pub groups: Vec<Group>,
}

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Group {
    pub id: Uuid,
    pub account: Source,
    pub library: Source,
    pub category: String,
    pub available: Option<i64>,
    pub confirmed: i64,
    pub skipped: i64,
    pub inaccessible: Option<i64>,
    pub conflicts: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub account: Source,
    pub library: Source,
    pub category: String,
    pub available: Option<i64>,
    pub inaccessible: Option<i64>,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Entry {
    pub object: Source,
    pub target: Option<Source>,
    pub outcome: Outcome,
    pub reason: Reason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Outcome {
    Confirmed,
    Skipped,
    Inaccessible,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Reason {
    Matched,
    Guest,
    Excluded,
    Unsupported,
    AccessDenied,
    Ambiguous,
    Unmatched,
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Confirmed => "Confirmed",
            Self::Skipped => "Skipped",
            Self::Inaccessible => "Inaccessible",
            Self::Conflict => "Conflict",
        })
    }
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Matched => "Confirmed match",
            Self::Guest => "Guest account",
            Self::Excluded => "Excluded by policy",
            Self::Unsupported => "Unsupported entry",
            Self::AccessDenied => "Access denied",
            Self::Ambiguous => "Ambiguous match",
            Self::Unmatched => "No match",
        })
    }
}

pub async fn sources(pool: &PgPool, actor: Uuid) -> Result<Vec<Source>, Error> {
    sqlx::query_scalar(
        "SELECT ARRAY(SELECT ROW(id,name) FROM migration_sources ORDER BY lower(name),id)
         WHERE EXISTS(SELECT FROM users WHERE id=$1 AND role='admin' AND enabled)",
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::Forbidden)
}

/// The current run, if the source has ever been started. The job and report
/// are read in the same snapshot as the administrator check.
pub async fn report(pool: &PgPool, actor: Uuid, source: Uuid) -> Result<Option<Report>, Error> {
    let (source, report) = sqlx::query_as::<_, (Option<Uuid>, Option<Report>)>(
        "SELECT s.id, (
             SELECT ROW(r.id, CASE WHEN j.id IS NULL THEN r.state ELSE 'final_queued' END, j.id,
                 ARRAY(
                     SELECT ROW(g.id,ROW(g.account_id,g.account_name),ROW(g.library_id,g.library_name),
                         g.category,g.available,
                         count(*) FILTER (WHERE e.outcome='confirmed'),
                         count(*) FILTER (WHERE e.outcome='skipped'),g.inaccessible,
                         count(*) FILTER (WHERE e.outcome='conflict'))
                     FROM migration_groups g LEFT JOIN migration_entries e ON e.group_id=g.id
                     WHERE g.run_id=r.id GROUP BY g.id
                     ORDER BY g.account_name,g.account_id,g.library_name,g.library_id,g.category
                 ))
             FROM migration_runs r LEFT JOIN migration_final_jobs j ON j.run_id=r.id
             WHERE r.source_id=s.id AND r.is_current
         )
         FROM users u LEFT JOIN migration_sources s ON s.id=$2
         WHERE u.id=$1 AND u.role='admin' AND u.enabled",
    )
    .bind(actor)
    .bind(source)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::Forbidden)?;
    source.ok_or(Error::NotFound)?;
    Ok(report)
}

#[derive(sqlx::FromRow)]
struct DetailPage {
    source_id: Option<Uuid>,
    run_id: Option<Uuid>,
    group_id: Option<Uuid>,
    total: i64,
    entries: Vec<Entry>,
}

pub async fn details(
    pool: &PgPool,
    actor: Uuid,
    source: Uuid,
    run: Uuid,
    group: Uuid,
    offset: i64,
) -> Result<browse::Page<Entry>, Error> {
    if offset < 0 {
        return Err(Error::Invalid);
    }
    let page = sqlx::query_as::<_, DetailPage>(
        "SELECT s.id AS source_id,r.id AS run_id,g.id AS group_id,
             (SELECT count(*) FROM migration_entries WHERE group_id=g.id) AS total,
             ARRAY(
                 SELECT ROW(ROW(object_id,object_name),
                     CASE WHEN target_id IS NOT NULL THEN ROW(target_id,target_name) END,
                     outcome,reason)
                 FROM migration_entries WHERE group_id=g.id
                 ORDER BY object_name,object_id LIMIT $5 OFFSET $6
             ) AS entries
         FROM users u LEFT JOIN migration_sources s ON s.id=$2
         LEFT JOIN migration_runs r ON r.source_id=s.id AND r.is_current AND r.id=$3
         LEFT JOIN migration_groups g ON g.run_id=r.id AND g.id=$4
         WHERE u.id=$1 AND u.role='admin' AND u.enabled",
    )
    .bind(actor)
    .bind(source)
    .bind(run)
    .bind(group)
    .bind(PAGE_SIZE)
    .bind(offset)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::Forbidden)?;
    page.source_id.ok_or(Error::NotFound)?;
    page.run_id.ok_or(Error::Stale)?;
    page.group_id.ok_or(Error::NotFound)?;
    Ok(browse::Page {
        total: page.total,
        items: page.entries,
    })
}

// Input is restricted to human-readable synthetic labels. Callers must never
// supply raw source records, authentication material, paths or connection URLs.
fn label(value: &str) -> Result<(), Error> {
    if value.is_empty()
        || value.len() > 160
        || value != value.trim()
        || !value
            .chars()
            .all(|c| c.is_alphanumeric() || " ._-'(),&".contains(c))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub async fn register(pool: &PgPool, actor: Uuid, name: &str) -> Result<Uuid, Error> {
    let mut tx = accounts::admin_transaction(pool, actor).await?;
    label(name)?;
    let source = sqlx::query_scalar("INSERT INTO migration_sources(name) VALUES($1) RETURNING id")
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(source)
}

#[derive(sqlx::FromRow)]
struct Current {
    id: Uuid,
    state: State,
    job: Option<Uuid>,
}

// All writers take locks in administrator, then source order. Read the
// current run in a separate statement after any concurrent writer commits.
async fn lock(
    pool: &PgPool,
    actor: Uuid,
    source: Uuid,
) -> Result<(Transaction<'_, Postgres>, Option<Current>), Error> {
    let mut tx = accounts::admin_transaction(pool, actor).await?;
    sqlx::query("SELECT id FROM migration_sources WHERE id=$1 FOR UPDATE")
        .bind(source)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    let current = sqlx::query_as(
        "SELECT r.id,r.state,j.id AS job FROM migration_runs r
         LEFT JOIN migration_final_jobs j ON j.run_id=r.id
         WHERE r.source_id=$1 AND r.is_current",
    )
    .bind(source)
    .fetch_optional(&mut *tx)
    .await?;
    Ok((tx, current))
}

enum Start {
    Replace,
    IfCurrent(Option<Uuid>),
}

/// Start from an administration form. None means the source had no run
/// when displayed. A queued rehearsal cannot be replaced from a form.
pub async fn start_if_current(
    pool: &PgPool,
    actor: Uuid,
    source: Uuid,
    expected: Option<Uuid>,
) -> Result<Uuid, Error> {
    enqueue(pool, actor, source, Start::IfCurrent(expected)).await
}

/// Queue a rehearsal for this source and supersede any previous rehearsal.
pub async fn start(pool: &PgPool, actor: Uuid, source: Uuid) -> Result<Uuid, Error> {
    enqueue(pool, actor, source, Start::Replace).await
}

async fn enqueue(
    pool: &PgPool,
    actor: Uuid,
    source: Uuid,
    condition: Start,
) -> Result<Uuid, Error> {
    let (mut tx, current) = lock(pool, actor, source).await?;
    if let Start::IfCurrent(expected) = condition {
        if current.as_ref().map(|run| run.id) != expected {
            return Err(Error::Stale);
        }
        if current
            .as_ref()
            .is_some_and(|run| run.state == State::Queued)
        {
            return Err(Error::Blocked);
        }
    }
    if let Some(old) = current {
        if old.job.is_some() {
            return Err(Error::Blocked);
        }
        sqlx::query("UPDATE migration_runs SET is_current=false WHERE id=$1")
            .bind(old.id)
            .execute(&mut *tx)
            .await?;
    }
    let run = sqlx::query_scalar(
        "INSERT INTO migration_runs(source_id,requested_by) VALUES($1,$2) RETURNING id",
    )
    .bind(source)
    .bind(actor)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(run)
}

/// Approve only the exact report being displayed. A repeat submission
/// returns the same pending job and never implies the import has executed.
pub async fn finalize(pool: &PgPool, actor: Uuid, source: Uuid, run: Uuid) -> Result<Uuid, Error> {
    let (mut tx, current) = lock(pool, actor, source).await?;
    let current = current.filter(|c| c.id == run).ok_or(Error::Stale)?;
    if current.state != State::Ready {
        return Err(Error::Blocked);
    }
    let job =
        match current.job {
            Some(job) => job,
            None => sqlx::query_scalar(
                "INSERT INTO migration_final_jobs(run_id,requested_by) VALUES($1,$2) RETURNING id",
            )
            .bind(run)
            .bind(actor)
            .fetch_one(&mut *tx)
            .await?,
        };
    tx.commit().await?;
    Ok(job)
}
