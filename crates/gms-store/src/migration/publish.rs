// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{Entry, Error, Outcome, Section, Source, State, label, lock};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

fn check(source: &Source) -> Result<(), Error> {
    if source.id.is_nil() {
        return Err(Error::Invalid);
    }
    label(&source.name)
}

// An explicit exclusion or denied sub-scope is not an unresolved match.
// Only known, fully accounted available data may proceed to approval.
fn complete(group: &Section) -> Result<bool, Error> {
    check(&group.account)?;
    check(&group.library)?;
    label(&group.category)?;
    let mut available = 0;
    let mut denied = 0;
    let mut conflict = false;
    for entry in &group.entries {
        check(&entry.object)?;
        if let Some(target) = &entry.target {
            check(target)?;
        }
        match entry.outcome {
            Outcome::Inaccessible => denied += 1,
            Outcome::Confirmed | Outcome::Skipped | Outcome::Conflict => available += 1,
        }
        conflict |= entry.outcome == Outcome::Conflict;
    }
    if group.available.is_some_and(|n| n < available)
        || group.inaccessible.is_some_and(|n| n < denied)
    {
        return Err(Error::Invalid);
    }
    Ok(!conflict
        && group.available == Some(available)
        && group.inaccessible.map_or(denied > 0, |n| n == denied))
}

async fn insert_entries(
    db: &mut PgConnection,
    group: Uuid,
    entries: &[Entry],
) -> Result<(), Error> {
    for batch in entries.chunks(512) {
        sqlx::query(
            "INSERT INTO migration_entries(group_id,object_id,object_name,target_id,target_name,outcome,reason)
             SELECT $1,* FROM unnest($2::uuid[],$3::text[],$4::uuid[],$5::text[],$6::text[],$7::text[])",
        )
        .bind(group)
        .bind(batch.iter().map(|e|e.object.id).collect::<Vec<_>>())
        .bind(batch.iter().map(|e|e.object.name.as_str()).collect::<Vec<_>>())
        .bind(batch.iter().map(|e|e.target.as_ref().map(|t|t.id)).collect::<Vec<_>>())
        .bind(batch.iter().map(|e|e.target.as_ref().map(|t|t.name.as_str())).collect::<Vec<_>>())
        .bind(batch.iter().map(|e|e.outcome).collect::<Vec<_>>())
        .bind(batch.iter().map(|e|e.reason).collect::<Vec<_>>())
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

/// Publish once from a controlled importer. Empty or incomplete reports
/// remain inspectable but never authorize a final operation.
pub async fn publish(
    pool: &PgPool,
    actor: Uuid,
    source: Uuid,
    run: Uuid,
    groups: &[Section],
) -> Result<(), Error> {
    let (mut tx, current) = lock(pool, actor, source).await?;
    let current = current.filter(|c| c.id == run).ok_or(Error::Stale)?;
    if current.state != State::Queued {
        return Err(Error::Blocked);
    }
    let mut ready = !groups.is_empty();
    for group in groups {
        ready &= complete(group)?;
        let id = sqlx::query_scalar(
            "INSERT INTO migration_groups(run_id,account_id,account_name,library_id,library_name,
                 category,available,inaccessible) VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id",
        )
        .bind(run)
        .bind(group.account.id)
        .bind(&group.account.name)
        .bind(group.library.id)
        .bind(&group.library.name)
        .bind(&group.category)
        .bind(group.available)
        .bind(group.inaccessible)
        .fetch_one(&mut *tx)
        .await?;
        insert_entries(&mut tx, id, &group.entries).await?;
    }
    sqlx::query(
        "UPDATE migration_runs SET state=$2,published_at=statement_timestamp() WHERE id=$1",
    )
    .bind(run)
    .bind(if ready { State::Ready } else { State::Blocked })
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
