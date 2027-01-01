// SPDX-License-Identifier: AGPL-3.0-or-later

//! Title metadata and scan roots for one configured media manager.

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    accounts::admin_transaction,
    catalog::ItemKind,
    managed::{Error, Service},
};

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Hit {
    pub id: Uuid,
    pub name: String,
    /// The manager's title directory, never derived from a GMS host path.
    pub path: String,
    pub year: Option<i32>,
    /// TMDB for a movie or TVDB for a series.
    pub provider: Option<i32>,
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Scope {
    instance: Uuid,
    revision: i64,
    pub service: Service,
    pub roots: Vec<Uuid>,
}

pub(crate) async fn save(
    db: &mut PgConnection,
    instance: Uuid,
    item: Uuid,
    path: &str,
    year: Option<i32>,
    provider: Option<i32>,
) -> Result<(), Error> {
    gms_arr::paths::validate_directory(path)?;
    let result = sqlx::query(
        "INSERT INTO managed_titles(library_id,instance_id,item_id,kind,path,year,provider)
         SELECT DISTINCT x.library_id,m.id,x.item_id,x.kind,$3,$4,$5
         FROM managed_instances m JOIN external_ids x
           ON x.library_id=m.library_id AND x.source=m.service
           AND x.instance=replace(m.id::text,'-','')
         WHERE m.id=$1 AND x.item_id=$2 AND x.kind IN ('movie','series')
         ON CONFLICT (instance_id,item_id) DO UPDATE
           SET path=excluded.path,year=excluded.year,provider=excluded.provider",
    )
    .bind(instance)
    .bind(item)
    .bind(path)
    .bind(year)
    .bind(provider)
    .execute(db)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// Return each active title managed by this instance once. An empty year
/// filter includes titles for which the service supplied no year.
pub async fn lookup(
    pool: &PgPool,
    actor: Uuid,
    instance: Uuid,
    kind: ItemKind,
    years: &[i32],
) -> Result<Vec<Hit>, Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    let service = configured(&mut tx, instance).await?.service;
    if !matches!(
        (service, kind),
        (Service::Radarr, ItemKind::Movie) | (Service::Sonarr, ItemKind::Series)
    ) {
        return Err(Error::Invalid);
    }
    // A movie may still have manual cuts after the manager withdraws its
    // file. Require a live managed source on the movie or a child episode.
    let hits = sqlx::query_as(
        "SELECT i.id,i.name,t.path,t.year,t.provider
         FROM managed_titles t JOIN gms_available_items($1) i ON i.id=t.item_id
         WHERE t.instance_id=$2 AND t.kind=$3
           AND (cardinality($4::integer[])=0 OR t.year=ANY($4))
           AND EXISTS (
               SELECT FROM managed_sources m
               JOIN items leaf ON leaf.id=m.item_id
               LEFT JOIN items season ON season.id=leaf.parent_id AND leaf.kind='episode'
               JOIN gms_active_files a ON a.edition_id=m.edition_id AND a.file_id=m.file_id
               JOIN media_files f ON f.id=a.file_id AND f.available AND NOT f.needs_review
               JOIN managed_roots r ON r.instance_id=m.instance_id AND r.root_id=f.root_id
               WHERE m.instance_id=t.instance_id AND coalesce(season.parent_id,leaf.id)=t.item_id
                 AND starts_with(r.remote || '/' || f.relative_path, t.path || '/')
           )
         ORDER BY i.name,i.id",
    )
    .bind(actor)
    .bind(instance)
    .bind(kind)
    .bind(years)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(hits)
}

pub(crate) async fn configured(db: &mut PgConnection, instance: Uuid) -> Result<Scope, Error> {
    sqlx::query_as(
        "SELECT id AS instance, revision, service, ARRAY(SELECT root_id FROM managed_roots
                               WHERE instance_id=m.id ORDER BY root_id) AS roots
         FROM managed_instances m WHERE m.id=$1",
    )
    .bind(instance)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Invalid)
}

/// Scope a scan to the roots explicitly mapped for this service instance.
pub async fn scope(pool: &PgPool, actor: Uuid, instance: Uuid) -> Result<Scope, Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    let result = configured(&mut tx, instance).await?;
    tx.commit().await?;
    Ok(result)
}
