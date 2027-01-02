// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only catalog pages for authenticated application keys.

pub mod shows;
pub mod video;

use sqlx::PgPool;
use uuid::Uuid;

use crate::browse;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Name,
    Latest,
}

#[derive(Debug, sqlx::FromRow)]
pub struct Title {
    pub id: Uuid,
    pub library_id: Uuid,
    pub kind: String,
    pub name: String,
    pub year: Option<i32>,
    pub tmdb: Option<String>,
    pub tvdb: Option<String>,
    pub created: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
}

enum Selection<'a> {
    Library(Uuid),
    Ids(&'a [Uuid]),
}

/// Return visible titles once each, in order of their first requested ID.
pub async fn details(pool: &PgPool, key: i64, ids: &[Uuid]) -> sqlx::Result<Vec<Title>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(read(pool, key, Selection::Ids(ids), Order::Name, 0, None)
        .await?
        .items)
}

/// Return available movies and series for one library of an authenticated
/// key. A missing grant also hides the count. The newest active file of
/// any episode determines the latest import of its series.
pub async fn titles(
    pool: &PgPool,
    key: i64,
    library: Uuid,
    order: Order,
    start: u32,
    limit: Option<u32>,
) -> sqlx::Result<browse::Page<Title>> {
    read(pool, key, Selection::Library(library), order, start, limit).await
}

async fn read(
    pool: &PgPool,
    key: i64,
    selection: Selection<'_>,
    order: Order,
    start: u32,
    limit: Option<u32>,
) -> sqlx::Result<browse::Page<Title>> {
    let (library, ids) = match selection {
        Selection::Library(id) => (Some(id), None),
        Selection::Ids(ids) => (None, Some(ids)),
    };
    // Keep ID requests independent of the library scan. Check grants
    // before expanding seasons, and only resolve video and provider
    // evidence for the requested page. Both dimensions must come from
    // one video track and fit an i32, so their product fits a bigint.
    let rows = sqlx::query(
        r#"WITH candidates AS (
             SELECT id,library_id,kind,name,0::bigint AS ordinal
             FROM items WHERE $2::uuid IS NOT NULL AND library_id=$2
             UNION ALL
             SELECT i.id,i.library_id,i.kind,i.name,r.ordinal
             FROM (
                 SELECT id,min(n) AS ordinal
                 FROM unnest($6::uuid[]) WITH ORDINALITY AS ids(id,n) GROUP BY id
             ) r JOIN items i ON i.id=r.id
         ), selected AS (
             SELECT c.* FROM candidates c
             JOIN catalog_key_grants g ON g.library_id=c.library_id AND g.key_id=$1
             WHERE c.kind IN ('movie','series')
         ), leaves AS (
             SELECT id,id AS leaf FROM selected WHERE kind='movie'
             UNION ALL
             SELECT i.id,ep.id FROM selected i
             JOIN items season ON season.parent_id=i.id
             JOIN items ep ON ep.parent_id=season.id
             WHERE i.kind='series'
         ), files AS (
             SELECT l.id,f.id AS file,f.imported_at FROM leaves l
             JOIN editions e ON e.item_id=l.leaf
             JOIN gms_primary_files a ON a.edition_id=e.id
             JOIN media_files f ON f.id=a.file_id AND f.available AND NOT f.needs_review
         ), available AS (
             SELECT id,max(imported_at) AS latest FROM files GROUP BY id
         ), page AS (
             SELECT i.id,i.library_id,i.kind,i.name,a.latest,
                    row_number() OVER (ORDER BY i.ordinal,CASE WHEN $3 THEN a.latest END DESC,
                                                CASE WHEN NOT $3 THEN i.name END,i.id) AS position
             FROM available a JOIN selected i ON i.id=a.id
             ORDER BY position LIMIT $4 OFFSET $5
         ), video AS (
             SELECT DISTINCT ON (p.id) p.id,t.width::integer,t.height::integer
             FROM page p JOIN files f ON f.id=p.id JOIN tracks t ON t.file_id=f.file
             WHERE p.kind='movie' AND t.kind='video' AND t.enabled IS NOT FALSE
               AND t.width BETWEEN 1 AND 2147483647 AND t.height BETWEEN 1 AND 2147483647
             ORDER BY p.id,t.width*t.height DESC,t.width DESC
         ), evidence AS (
             SELECT p.id,lower(x.source COLLATE "C") AS field,x.external_id COLLATE "C" AS value
             FROM page p JOIN external_ids x ON x.item_id=p.id
             WHERE lower(x.source COLLATE "C") IN ('tmdb','tvdb')
             UNION ALL
             SELECT p.id,v.field,v.value
             FROM page p JOIN managed_titles t ON t.item_id=p.id
             CROSS JOIN LATERAL (VALUES
                 ('year',t.year::text),
                 (CASE t.kind WHEN 'movie' THEN 'tmdb' WHEN 'series' THEN 'tvdb' END,t.provider::text)
             ) v(field,value)
             UNION ALL
             SELECT p.id,'year',extract(year FROM r.premiere_at AT TIME ZONE 'UTC')::integer::text
             FROM page p JOIN premieres r ON r.item_id=p.id
         ), resolved AS (
             SELECT id,field,min(value) AS value FROM evidence
             GROUP BY id,field
             HAVING min(value)=max(value) AND min(value) ~ '^[1-9][0-9]{0,9}$'
                AND pg_input_is_valid(min(value),'integer')
         )
         SELECT counts.total,p.id,p.library_id,p.kind,p.name,
                to_char(p.latest AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS created,
                v.width,v.height,y.value::integer AS year,m.value AS tmdb,t.value AS tvdb
         FROM (SELECT count(*) AS total FROM available) counts
         LEFT JOIN page p ON true
         LEFT JOIN video v ON v.id=p.id
         LEFT JOIN resolved y ON y.id=p.id AND y.field='year' AND length(y.value)<=4
         LEFT JOIN resolved m ON m.id=p.id AND m.field='tmdb'
         LEFT JOIN resolved t ON t.id=p.id AND t.field='tvdb'
         ORDER BY p.position"#,
    )
    .bind(key)
    .bind(library)
    .bind(order == Order::Latest)
    .bind(limit.map(i64::from))
    .bind(i64::from(start))
    .bind(ids)
    .fetch_all(pool)
    .await?;
    browse::page_from_rows(rows)
}
