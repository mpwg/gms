// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ordered sets of playable movies and series across libraries.

use crate::{
    accounts::{AccountError, admin_transaction},
    browse,
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("administrator access required")]
    Forbidden,
    #[error("collection or item not found")]
    Missing,
    #[error("invalid collection data")]
    Invalid,
    #[error("collection storage unavailable")]
    Database(#[from] sqlx::Error),
}

impl From<AccountError> for Error {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::Database(err) => Self::Database(err),
            _ => Self::Forbidden,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Add,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Collection {
    pub id: Uuid,
    pub name: String,
    pub locked: bool,
}

/// An empty collection can be populated later using the returned ID.
pub async fn create(
    pool: &PgPool,
    actor: Uuid,
    name: &str,
    ids: &[Uuid],
    locked: bool,
) -> Result<Uuid, Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    if name.trim().is_empty() || name.contains(char::is_control) {
        return Err(Error::Invalid);
    }
    let id = sqlx::query_scalar("INSERT INTO collections(name,locked) VALUES($1,$2) RETURNING id")
        .bind(name.trim())
        .bind(locked)
        .fetch_one(&mut *tx)
        .await?;
    edit(&mut tx, actor, id, ids, Change::Add).await?;
    tx.commit().await?;
    Ok(id)
}

/// Serialize edits to keep each batch in the order of its first occurrences.
pub async fn change(
    pool: &PgPool,
    actor: Uuid,
    collection: Uuid,
    ids: &[Uuid],
    operation: Change,
) -> Result<(), Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    sqlx::query("SELECT id FROM collections WHERE id=$1 FOR UPDATE")
        .bind(collection)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Missing)?;
    edit(&mut tx, actor, collection, ids, operation).await?;
    tx.commit().await?;
    Ok(())
}

async fn edit(
    db: &mut PgConnection,
    actor: Uuid,
    collection: Uuid,
    ids: &[Uuid],
    operation: Change,
) -> Result<(), Error> {
    if ids.is_empty() {
        return Ok(());
    }
    // Both operations use the same visibility snapshot. Any missing title
    // rolls back the entire batch, including a newly inserted collection.
    let complete: bool = sqlx::query_scalar(
        "WITH requested AS (
             SELECT id,min(n) AS ordinal FROM unnest($3::uuid[]) WITH ORDINALITY AS r(id,n)
             GROUP BY id
         ), allowed AS (
             SELECT i.id,i.library_id,i.kind,r.ordinal FROM requested r
             JOIN gms_available_items($1) i ON i.id=r.id AND i.kind IN ('movie','series')
         ), added AS (
             INSERT INTO collection_members(collection_id,library_id,item_id,item_kind)
             SELECT $2,library_id,id,kind FROM allowed WHERE $4 ORDER BY ordinal
             ON CONFLICT (collection_id,item_id) DO NOTHING
         ), removed AS (
             DELETE FROM collection_members m USING allowed a
             WHERE NOT $4 AND m.collection_id=$2 AND m.item_id=a.id
         )
         SELECT (SELECT count(*) FROM requested)=(SELECT count(*) FROM allowed)",
    )
    .bind(actor)
    .bind(collection)
    .bind(ids)
    .bind(operation == Change::Add)
    .fetch_one(db)
    .await?;
    if !complete {
        return Err(Error::Missing);
    }
    Ok(())
}

/// Distinguish an unavailable item from an accessible item with no collections.
pub async fn for_item(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    start: u32,
    limit: Option<u32>,
) -> Result<browse::Page<Collection>, Error> {
    let rows = sqlx::query(
        "WITH matches AS (
             SELECT c.id,c.name,c.locked FROM collections c
             JOIN collection_members m ON m.collection_id=c.id WHERE m.item_id=$2
         ), page AS (
             SELECT * FROM matches ORDER BY name,id LIMIT $3 OFFSET $4
         )
         SELECT counts.total,p.id,p.name,p.locked FROM (SELECT count(*) AS total FROM matches) counts
         LEFT JOIN page p ON true
         WHERE EXISTS (SELECT FROM gms_available_items($1) WHERE id=$2)
         ORDER BY p.name,p.id",
    )
    .bind(actor)
    .bind(item)
    .bind(limit.map(i64::from))
    .bind(i64::from(start))
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Err(Error::Missing);
    }
    Ok(browse::page_from_rows(rows)?)
}

/// Empty, hidden and unknown collections are indistinguishable to readers.
pub async fn members(
    pool: &PgPool,
    actor: Uuid,
    collection: Uuid,
) -> Result<Option<Vec<Uuid>>, Error> {
    let ids = sqlx::query_scalar(
        "SELECT m.item_id FROM collection_members m
         JOIN gms_available_items($1) i ON i.id=m.item_id
         WHERE m.collection_id=$2 ORDER BY m.position",
    )
    .bind(actor)
    .bind(collection)
    .fetch_all(pool)
    .await?;
    Ok((!ids.is_empty()).then_some(ids))
}
