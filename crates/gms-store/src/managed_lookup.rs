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
    pub library: Uuid,
    pub name: String,
    pub service: Service,
    pub roots: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Episode {
    pub id: Uuid,
    pub season: i32,
    pub number: i32,
    pub name: String,
    /// Full file path in this Sonarr instance's namespace.
    pub path: String,
    /// A unique, positive episode ID supplied by this instance.
    pub tvdb: Option<i32>,
}

#[derive(Debug, sqlx::FromRow)]
pub struct SubtitleSource {
    pub item: Uuid,
    pub file: Uuid,
}

#[derive(Debug, sqlx::FromRow)]
pub struct SubtitleTarget {
    pub path: String,
    pub item: Uuid,
}

/// Resolve one batch of manager paths exactly as returned by the title
/// lookup. Keep all active matches so the caller can reject ambiguities.
pub async fn subtitle_targets(
    pool: &PgPool,
    actor: Uuid,
    instance: Uuid,
    paths: &[String],
) -> Result<Vec<SubtitleTarget>, Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    let hits = active_titles(&mut tx, actor, instance, None, &[], Some(paths)).await?;
    tx.commit().await?;
    Ok(hits
        .into_iter()
        .map(|hit| SubtitleTarget {
            path: hit.path,
            item: hit.id,
        })
        .collect())
}

enum Target {
    Direct(Uuid),
    Series(Uuid),
}

/// A series directory notification covers the series' active episode
/// files. Keep this scope separate from a direct item refresh.
pub async fn series_subtitle_sources(
    pool: &PgPool,
    actor: Uuid,
    instance: Uuid,
    series: Uuid,
    after: Option<Uuid>,
) -> Result<Vec<SubtitleSource>, Error> {
    source_page(pool, actor, instance, Target::Series(series), after).await
}

/// Return up to 128 managed files for a library or one exact movie or
/// episode. Resume after the last file ID. Recheck the file before use.
pub async fn subtitle_sources(
    pool: &PgPool,
    actor: Uuid,
    instance: Uuid,
    target: Uuid,
    after: Option<Uuid>,
) -> Result<Vec<SubtitleSource>, Error> {
    source_page(pool, actor, instance, Target::Direct(target), after).await
}

async fn source_page(
    pool: &PgPool,
    actor: Uuid,
    instance: Uuid,
    target: Target,
    after: Option<Uuid>,
) -> Result<Vec<SubtitleSource>, Error> {
    let (direct, series) = match target {
        Target::Direct(id) => (Some(id), None),
        Target::Series(id) => (None, Some(id)),
    };
    let mut tx = admin_transaction(pool, actor).await?;
    // Filter the target before collapsing shared files. A library refresh
    // takes the lowest matching item ID, an episode keeps its own ID.
    // media_files_scan_identity makes the four stamp fields all-or-none.
    let page = sqlx::query_as(
        "SELECT DISTINCT ON (m.file_id) m.item_id AS item,m.file_id AS file
         FROM managed_sources m
         JOIN gms_readable_libraries($1) l ON l.id=m.library_id
         JOIN items leaf ON leaf.id=m.item_id AND leaf.kind IN ('movie','episode')
         LEFT JOIN items season ON season.id=leaf.parent_id AND leaf.kind='episode'
         JOIN managed_titles t ON t.instance_id=m.instance_id
           AND t.item_id=coalesce(season.parent_id,leaf.id)
         JOIN gms_active_files a ON a.edition_id=m.edition_id AND a.file_id=m.file_id
         JOIN media_files f ON f.id=a.file_id AND f.available AND NOT f.needs_review
           AND f.fs_device IS NOT NULL
         JOIN managed_roots r ON r.instance_id=m.instance_id AND r.root_id=f.root_id
         WHERE m.instance_id=$2 AND (m.library_id=$3 OR m.item_id=$3
           OR (t.kind='series' AND season.parent_id=$5))
           AND ($4::uuid IS NULL OR m.file_id>$4)
           AND starts_with(r.remote || '/' || f.relative_path, t.path || '/')
         ORDER BY m.file_id,m.item_id LIMIT 128",
    )
    .bind(actor)
    .bind(instance)
    .bind(direct)
    .bind(after)
    .bind(series)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(page)
}

/// Return the current managed episodes of one series in playback order.
/// A shared file can belong to several episodes, each with its own ID.
pub async fn episodes(
    pool: &PgPool,
    actor: Uuid,
    instance: Uuid,
    series: Uuid,
) -> Result<Vec<Episode>, Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    if configured(&mut tx, instance).await?.service != Service::Sonarr {
        return Err(Error::Invalid);
    }

    // A playable manual cut cannot stand in for the manager's exact
    // edition/file link. Never choose between conflicting provider IDs.
    let episodes = sqlx::query_as(
        "SELECT e.id,s.index_number AS season,e.index_number AS number,e.name,
                r.remote || '/' || f.relative_path AS path,
                CASE WHEN x.value ~ '^[1-9][0-9]{0,9}$' AND pg_input_is_valid(x.value,'integer')
                     THEN x.value::integer END AS tvdb
         FROM managed_titles t
         JOIN gms_readable_libraries($1) l ON l.id=t.library_id
         JOIN items s ON s.parent_id=t.item_id AND s.kind='season'
         JOIN items e ON e.parent_id=s.id AND e.kind='episode'
         JOIN managed_sources m ON m.instance_id=t.instance_id AND m.item_id=e.id
         JOIN gms_active_files a ON a.edition_id=m.edition_id AND a.file_id=m.file_id
         JOIN media_files f ON f.id=a.file_id AND f.available AND NOT f.needs_review
         JOIN managed_roots r ON r.instance_id=m.instance_id AND r.root_id=f.root_id
         LEFT JOIN LATERAL (
             SELECT min(external_id) AS value FROM external_ids
             WHERE item_id=e.id AND source='tvdb' AND instance=$4 AND kind='episode'
             HAVING count(*)=1
         ) x ON true
         WHERE t.instance_id=$2 AND t.item_id=$3 AND t.kind='series'
           AND starts_with(r.remote || '/' || f.relative_path, t.path || '/')
         ORDER BY s.index_number,e.index_number,e.id",
    )
    .bind(actor)
    .bind(instance)
    .bind(series)
    .bind(format!("sonarr:{}", instance.simple()))
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(episodes)
}

pub(crate) struct Title {
    pub path: String,
    pub year: Option<i32>,
    pub provider: Option<i32>,
    pub sort_title: Option<String>,
    pub genres: Vec<String>,
}

pub(crate) async fn save(
    db: &mut PgConnection,
    instance: Uuid,
    item: Uuid,
    title: Title,
) -> Result<(), Error> {
    gms_arr::paths::validate_directory(&title.path)?;
    let result = sqlx::query(
        "INSERT INTO managed_titles(library_id,instance_id,item_id,kind,path,year,provider,sort_title,genres)
         SELECT DISTINCT x.library_id,m.id,x.item_id,x.kind,$3,$4,$5,$6,$7
         FROM managed_instances m JOIN external_ids x
           ON x.library_id=m.library_id AND x.source=m.service
           AND x.instance=replace(m.id::text,'-','')
         WHERE m.id=$1 AND x.item_id=$2 AND x.kind IN ('movie','series')
         ON CONFLICT (instance_id,item_id) DO UPDATE
           SET path=excluded.path,year=excluded.year,provider=excluded.provider,
               sort_title=excluded.sort_title,genres=excluded.genres",
    )
    .bind(instance)
    .bind(item)
    .bind(title.path)
    .bind(title.year)
    .bind(title.provider)
    .bind(title.sort_title)
    .bind(title.genres)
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
    let hits = active_titles(&mut tx, actor, instance, Some(kind), years, None).await?;
    tx.commit().await?;
    Ok(hits)
}

async fn active_titles(
    db: &mut PgConnection,
    actor: Uuid,
    instance: Uuid,
    kind: Option<ItemKind>,
    years: &[i32],
    paths: Option<&[String]>,
) -> sqlx::Result<Vec<Hit>> {
    // A movie may still have manual cuts after the manager withdraws its
    // file. Require a live managed source on the movie or a child episode.
    sqlx::query_as(
        "SELECT i.id,i.name,t.path,t.year,t.provider
         FROM managed_titles t JOIN gms_available_items($1) i ON i.id=t.item_id
         WHERE t.instance_id=$2 AND ($3::text IS NULL OR t.kind=$3)
           AND (cardinality($4::integer[])=0 OR t.year=ANY($4))
           AND ($5::text[] IS NULL OR t.path COLLATE \"C\"=ANY($5))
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
    .bind(paths)
    .fetch_all(db)
    .await
}

/// Read only product identities for the configured registry. The administrator
/// check uses the same snapshot even when no requested registration exists.
pub async fn services(
    pool: &PgPool,
    actor: Uuid,
    instances: &[Uuid],
) -> Result<Vec<(Uuid, Service)>, Error> {
    sqlx::query_scalar(
        "SELECT ARRAY(SELECT ROW(id,service) FROM managed_instances WHERE id=ANY($2) ORDER BY id)
         WHERE EXISTS(SELECT FROM users WHERE id=$1 AND enabled AND role='admin')",
    )
    .bind(actor)
    .bind(instances)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::Forbidden)
}

pub(crate) async fn configured(db: &mut PgConnection, instance: Uuid) -> Result<Scope, Error> {
    sqlx::query_as(
        "SELECT m.id AS instance,m.revision,m.service,m.library_id AS library,l.name,
                ARRAY(SELECT root_id FROM managed_roots WHERE instance_id=m.id ORDER BY root_id) AS roots
         FROM managed_instances m JOIN libraries l ON l.id=m.library_id WHERE m.id=$1",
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
