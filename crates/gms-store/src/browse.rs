// SPDX-License-Identifier: AGPL-3.0-or-later

//! Catalog reads scoped to the actor from the authenticated session.

use sqlx::{FromRow, PgPool, Row};
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
pub struct Library {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, sqlx::FromRow)]
pub struct Entry {
    pub id: Uuid,
    pub library_id: Uuid,
    pub name: String,
    pub kind: String,
    pub parent_id: Option<Uuid>,
    pub index_number: Option<i32>,
    pub series_id: Option<Uuid>,
    pub season_id: Option<Uuid>,
    pub parent_index_number: Option<i32>,
    pub series_name: Option<String>,
    pub season_name: Option<String>,
}

#[derive(Debug, Default)]
pub struct Filter<'a> {
    /// Restrict results to these items. An empty slice includes all item IDs.
    pub ids: &'a [Uuid],
    /// A library, series or season. Without a parent all levels are eligible.
    pub parent_id: Option<Uuid>,
    pub series_id: Option<Uuid>,
    pub season_id: Option<Uuid>,
    /// The season number of an episode.
    pub season: Option<i32>,
    /// Lowercase catalog kinds. An empty slice includes every kind.
    pub kinds: &'a [&'a str],
    pub search_term: Option<&'a str>,
    /// Include descendants beyond the given parent's immediate children.
    pub recursive: bool,
    pub start_index: u32,
    pub limit: Option<u32>,
}

#[derive(Debug)]
pub struct Page {
    pub items: Vec<Entry>,
    pub total: i64,
}

pub async fn libraries(pool: &PgPool, actor: Uuid) -> sqlx::Result<Vec<Library>> {
    sqlx::query_as("SELECT id, name, kind FROM gms_readable_libraries($1) ORDER BY name, id")
        .bind(actor)
        .fetch_all(pool)
        .await
}

pub async fn detail(pool: &PgPool, actor: Uuid, item_id: Uuid) -> sqlx::Result<Option<Entry>> {
    let filter = Filter {
        ids: &[item_id],
        ..Default::default()
    };
    let page = items(pool, actor, &filter).await?;
    Ok(page.items.into_iter().next())
}

pub async fn items(pool: &PgPool, actor: Uuid, filter: &Filter<'_>) -> sqlx::Result<Page> {
    // EXISTS checks files for the candidate, its episodes or its seasons' episodes
    // without counting editions twice. The final left join preserves the total
    // in the same snapshot even for an offset past the last row.
    let rows = sqlx::query(
        r#"WITH matches AS (
             SELECT i.id, i.library_id, i.name, i.kind, i.parent_id, i.index_number,
                    series.id AS series_id, series.name AS series_name,
                    season.id AS season_id, season.name AS season_name,
                    season.index_number AS parent_index_number
             FROM gms_readable_libraries($1) l
             JOIN items i ON i.library_id = l.id
             LEFT JOIN items season ON i.kind = 'episode' AND season.id = i.parent_id
             LEFT JOIN items series ON series.id = CASE i.kind
                 WHEN 'season' THEN i.parent_id WHEN 'episode' THEN season.parent_id END
             WHERE (cardinality($2::uuid[]) = 0 OR i.id = ANY($2))
               AND ($3::uuid IS NULL OR series.id = $3)
               AND ($4::uuid IS NULL OR season.id = $4)
               AND (cardinality($5::text[]) = 0 OR i.kind = ANY($5))
               AND ($6::integer IS NULL OR season.index_number = $6)
               AND ($7::uuid IS NULL OR coalesce(i.parent_id, i.library_id) = $7
                    OR ($8 AND $7 IN (i.library_id, series.id)))
               AND ($9::text IS NULL OR strpos(casefold(i.name COLLATE "pg_unicode_fast"),
                                              casefold($9 COLLATE "pg_unicode_fast")) > 0)
               AND EXISTS (
                   SELECT FROM (
                       SELECT i.id
                       UNION ALL
                       SELECT id FROM items WHERE parent_id = i.id AND i.kind = 'season'
                       UNION ALL
                       SELECT ep.id FROM items s JOIN items ep ON ep.parent_id = s.id
                       WHERE s.parent_id = i.id AND i.kind = 'series'
                   ) leaf
                   JOIN editions e ON e.item_id = leaf.id
                   JOIN edition_files ef ON ef.edition_id = e.id
                   JOIN media_files f ON f.id = ef.file_id AND f.available
               )
         ), page AS (
             SELECT *, row_number() OVER (
                 ORDER BY parent_index_number, index_number, name, id
             ) AS position
             FROM matches ORDER BY position LIMIT $10 OFFSET $11
         )
         SELECT counts.total, page.*
         FROM (SELECT count(*) AS total FROM matches) counts
         LEFT JOIN page ON true ORDER BY page.position"#,
    )
    .bind(actor)
    .bind(filter.ids)
    .bind(filter.series_id)
    .bind(filter.season_id)
    .bind(filter.kinds)
    .bind(filter.season)
    .bind(filter.parent_id)
    .bind(filter.recursive)
    .bind(filter.search_term)
    .bind(filter.limit.map(i64::from))
    .bind(i64::from(filter.start_index))
    .fetch_all(pool)
    .await?;
    let mut page = Page {
        items: Vec::with_capacity(rows.len()),
        total: 0,
    };
    for row in rows {
        page.total = row.try_get("total")?;
        if row.try_get::<Option<Uuid>, _>("id")?.is_some() {
            page.items.push(Entry::from_row(&row)?);
        }
    }
    Ok(page)
}
