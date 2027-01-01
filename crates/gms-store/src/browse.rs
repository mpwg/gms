// SPDX-License-Identifier: AGPL-3.0-or-later

//! Catalog reads scoped to the actor from the authenticated session.

use sqlx::{FromRow, PgPool, Row, postgres::PgRow};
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
    pub premiere_date: Option<String>,
    pub primary_tag: Option<Uuid>,
    // Older projections used while upgrading lack backdrops and translations.
    #[sqlx(default)]
    pub backdrop_tag: Option<Uuid>,
    #[sqlx(default)]
    pub overview: Option<String>,
    #[sqlx(default)]
    pub original_title: Option<String>,
    #[sqlx(default)]
    pub tagline: Option<String>,
}

#[derive(Debug, Default)]
pub struct Filter<'a> {
    /// Restrict results to these items. An empty slice includes all item IDs.
    pub ids: &'a [Uuid],
    pub is_favorite: Option<bool>,
    /// Require a scheduled episode and order releases chronologically.
    pub upcoming: bool,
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
pub struct Page<T = Entry> {
    pub items: Vec<T>,
    pub total: i64,
}

impl<T> Default for Page<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            total: 0,
        }
    }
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
    // The final left join preserves the total in the same snapshot even
    // for an offset past the last row.
    let rows = sqlx::query(
        r#"WITH matches AS (
             SELECT i.* FROM gms_catalog_entries($1) i
             WHERE (cardinality($2::uuid[]) = 0 OR i.id = ANY($2))
               AND ($3::uuid IS NULL OR i.series_id = $3)
               AND ($4::uuid IS NULL OR i.season_id = $4)
               AND (cardinality($5::text[]) = 0 OR i.kind = ANY($5))
               AND ($6::integer IS NULL OR i.parent_index_number = $6)
               AND ($7::uuid IS NULL OR coalesce(i.parent_id, i.library_id) = $7
                    OR ($8 AND $7 IN (i.library_id, i.series_id)))
               AND ($9::text IS NULL OR strpos(casefold(i.name COLLATE "pg_unicode_fast"),
                                              casefold($9 COLLATE "pg_unicode_fast")) > 0)
               AND ($12::boolean IS NULL OR $12 = EXISTS (
                   SELECT FROM user_item_data d
                   WHERE d.user_id = $1 AND d.item_id = i.id AND d.is_favorite
               ))
               AND (NOT $13 OR (i.kind='episode' AND i.premiere_at >= now()))
         ), page AS (
             SELECT *, row_number() OVER (
                 ORDER BY CASE WHEN $13 THEN premiere_at END,
                          parent_index_number, index_number, name, id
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
    .bind(filter.is_favorite)
    .bind(filter.upcoming)
    .fetch_all(pool)
    .await?;
    page_from_rows(rows)
}

/// A left join returns a null item ID on an empty page, preserving the total.
pub(crate) fn page_from_rows<T>(rows: Vec<PgRow>) -> sqlx::Result<Page<T>>
where
    T: for<'r> FromRow<'r, PgRow>,
{
    let mut page = Page {
        items: Vec::with_capacity(rows.len()),
        total: 0,
    };
    for row in rows {
        page.total = row.try_get("total")?;
        if row.try_get::<Option<Uuid>, _>("id")?.is_some() {
            page.items.push(T::from_row(&row)?);
        }
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = false)]
    #[ignore = "requires a disposable PostgreSQL cluster"]
    async fn only_a_null_id_can_omit_the_item_columns(pool: PgPool) -> sqlx::Result<()> {
        let rows = sqlx::query("SELECT 3::bigint AS total, NULL::uuid AS id")
            .fetch_all(&pool)
            .await?;
        let empty: Page = page_from_rows(rows)?;
        assert_eq!(empty.total, 3);
        assert!(empty.items.is_empty());

        let rows = sqlx::query("SELECT 3::bigint AS total, $1::uuid AS id")
            .bind(Uuid::from_u128(1))
            .fetch_all(&pool)
            .await?;
        let incomplete: sqlx::Result<Page> = page_from_rows(rows);
        assert!(matches!(incomplete, Err(sqlx::Error::ColumnNotFound(_))));
        Ok(())
    }
}
