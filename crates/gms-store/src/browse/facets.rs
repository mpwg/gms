// SPDX-License-Identifier: AGPL-3.0-or-later

//! Filter choices from the viewer's accessible catalog.

use super::Filter;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Genre {
    pub name: String,
    /// Stable identity across spelling variants in different libraries.
    pub key: String,
    pub movies: i64,
    pub series: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Year {
    pub year: i32,
    pub movies: i64,
    pub series: i64,
    pub episodes: i64,
}

#[derive(Debug, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct Facets {
    pub genres: Vec<Genre>,
    pub years: Vec<Year>,
    pub audio: Vec<String>,
    pub subtitles: Vec<String>,
    /// Selected visible items, including those without a year or genre.
    pub total: i64,
}

/// Only parent, recursion and kinds constrain the options. Do not remove
/// alternatives based on the viewer's selected year, genre or page.
/// Only scanned tracks provide language evidence. Sidecar delivery indices
/// outlive their files and cannot establish current subtitle availability.
pub async fn load(pool: &PgPool, actor: Uuid, filter: &Filter<'_>) -> sqlx::Result<Facets> {
    Ok(snapshot(pool, actor, filter, None).await?.choices)
}

/// A genre detail can name a folder with no visible children.
pub async fn genre(pool: &PgPool, actor: Uuid, name: String) -> sqlx::Result<Genre> {
    let result = snapshot(pool, actor, &Filter::default(), Some(&name)).await?;
    let key = result.requested_key.ok_or(sqlx::Error::RowNotFound)?;
    Ok(result
        .choices
        .genres
        .into_iter()
        .find(|g| g.key == key)
        .unwrap_or(Genre {
            name,
            key,
            movies: 0,
            series: 0,
        }))
}

#[derive(sqlx::FromRow)]
struct Snapshot {
    #[sqlx(flatten)]
    choices: Facets,
    requested_key: Option<String>,
}

async fn snapshot(
    pool: &PgPool,
    actor: Uuid,
    filter: &Filter<'_>,
    requested: Option<&str>,
) -> sqlx::Result<Snapshot> {
    sqlx::query_as(
        r#"WITH visible AS (
             SELECT i.id,i.kind,m.genres,
                    coalesce(m.year,extract(year FROM p.premiere_at AT TIME ZONE 'UTC')::integer) AS year
             FROM gms_available_items($1) i
             LEFT JOIN items season ON i.kind='episode' AND season.id=i.parent_id
             LEFT JOIN premieres p ON p.item_id=i.id
             LEFT JOIN LATERAL gms_item_categories(i.id,i.library_id,i.kind) m
                    ON i.kind IN ('movie','series')
             WHERE ($2::uuid IS NULL OR coalesce(i.parent_id,i.library_id)=$2
                    OR ($3 AND $2 IN (i.library_id,season.parent_id)))
               AND (cardinality($4::text[])=0 OR i.kind=ANY($4))
         ), languages AS (
             SELECT DISTINCT t.kind,
                    coalesce(nullif(lower(btrim(t.language,E' \t\n\r') COLLATE "C"),''),'und') AS code
             FROM visible v
             JOIN editions e ON e.item_id=v.id
             JOIN gms_active_files a ON a.edition_id=e.id
             JOIN media_files f ON f.id=a.file_id AND f.available AND NOT f.needs_review
             JOIN tracks t ON t.file_id=f.id
             WHERE $3 AND t.kind IN ('audio','subtitle') AND t.enabled IS NOT FALSE
         )
         SELECT ARRAY(
             SELECT ROW(min(name COLLATE "C"), casefold(name COLLATE "pg_unicode_fast"),
                        count(DISTINCT id) FILTER (WHERE kind='movie'),
                        count(DISTINCT id) FILTER (WHERE kind='series'))
             FROM visible CROSS JOIN LATERAL unnest(genres) g(name)
             WHERE btrim(name)<>''
             GROUP BY casefold(name COLLATE "pg_unicode_fast")
             ORDER BY casefold(name COLLATE "pg_unicode_fast")
         ) AS genres,
         ARRAY(
             SELECT ROW(year,
                        count(*) FILTER (WHERE kind='movie'),
                        count(*) FILTER (WHERE kind='series'),
                        count(*) FILTER (WHERE kind='episode'))
             FROM visible WHERE year IS NOT NULL GROUP BY year ORDER BY year
         ) AS years,
         ARRAY(SELECT code FROM languages WHERE kind='audio' ORDER BY code) AS audio,
         ARRAY(SELECT code FROM languages WHERE kind='subtitle' ORDER BY code) AS subtitles,
         (SELECT count(*) FROM visible) AS total,
         casefold($5::text COLLATE "pg_unicode_fast") AS requested_key"#,
    )
    .bind(actor)
    .bind(filter.parent_id)
    .bind(filter.recursive)
    .bind(filter.kinds)
    .bind(requested)
    .fetch_one(pool)
    .await
}
