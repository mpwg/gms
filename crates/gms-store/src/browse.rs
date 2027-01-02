// SPDX-License-Identifier: AGPL-3.0-or-later

//! Catalog reads scoped to the actor from the authenticated session.

pub mod counts;
pub mod facets;
pub mod latest;

use sqlx::{FromRow, PgPool, Postgres, QueryBuilder, Row, postgres::PgRow};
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
    // Older projections lack translations, artwork or manager fields.
    #[sqlx(default)]
    pub backdrop_tag: Option<Uuid>,
    #[sqlx(default)]
    pub overview: Option<String>,
    #[sqlx(default)]
    pub original_title: Option<String>,
    #[sqlx(default)]
    pub tagline: Option<String>,
    #[sqlx(default)]
    pub sort_name: Option<String>,
    #[sqlx(default)]
    pub genres: Vec<String>,
    #[sqlx(default)]
    pub production_year: Option<i32>,
    #[sqlx(default)]
    pub video_container: Option<String>,
    #[sqlx(default)]
    pub runtime_ticks: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

#[derive(Debug, Default)]
pub struct Filter<'a> {
    /// Restrict results to these items. An empty slice includes all item IDs.
    pub ids: &'a [Uuid],
    pub is_favorite: Option<bool>,
    /// Require a scheduled episode and order releases chronologically.
    pub upcoming: bool,
    /// A library, series, season or collection. Without a parent all levels are eligible.
    pub parent_id: Option<Uuid>,
    pub series_id: Option<Uuid>,
    pub season_id: Option<Uuid>,
    /// The season number of an episode.
    pub season: Option<i32>,
    /// Lowercase catalog kinds. An empty slice includes every kind.
    pub kinds: &'a [&'a str],
    /// Match any listed production year and any listed genre.
    /// Empty slices leave their respective filters disabled.
    pub years: &'a [i32],
    pub genres: &'a [String],
    /// A valid but unknown genre ID resolves to an empty selection.
    /// This condition intersects with the independent genre name filter.
    pub genres_by_id: Option<&'a [String]>,
    pub sort_name: Option<SortDirection>,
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

/// Apply personal menu settings to the current grants, keeping unranked
/// libraries in name order. Including a hidden view never confers access.
pub async fn views(pool: &PgPool, actor: Uuid, include_hidden: bool) -> sqlx::Result<Vec<Library>> {
    sqlx::query_as(
        r#"WITH preferences AS (
               SELECT settings FROM user_configuration WHERE user_id=$1
           )
           SELECT id,name,kind FROM gms_readable_libraries($1)
           WHERE $2 OR NOT EXISTS (
               SELECT FROM preferences
               WHERE settings->'MyMediaExcludes' ? replace(id::text,'-','')
           )
           ORDER BY array_position(ARRAY(
               SELECT jsonb_array_elements_text(settings->'OrderedViews')::uuid FROM preferences
           ),id), name, id"#,
    )
    .bind(actor)
    .bind(include_hidden)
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
    if matches!(filter.genres_by_id, Some([])) {
        return Ok(Page::default());
    }

    // Only fixed SQL fragments enter push(). Bind each value next to its
    // predicate, especially the different UUIDs that constrain an episode.
    let mut query = QueryBuilder::<Postgres>::new(
        "WITH visible AS (
             SELECT i.*, membership.position AS collection_position,
                    gms_item_sort_name(i.kind,i.index_number,i.parent_index_number,i.name,m.sort_title) AS sort_name,
                    coalesce(m.genres,'{}'::text[]) AS genres,
                    coalesce(m.year,extract(year FROM i.premiere_at AT TIME ZONE 'UTC')::integer)
                        AS production_year
             FROM gms_catalog_entries(",
    );
    query.push_bind(actor).push(
        ") i LEFT JOIN LATERAL gms_item_categories(i.id,i.library_id,i.kind) m
           ON i.kind IN ('movie','series')
           LEFT JOIN collection_members membership ON membership.item_id=i.id
                AND membership.collection_id=",
    );
    query.push_bind(filter.parent_id).push(" WHERE true");
    restrict_items(&mut query, actor, filter);
    query.push("), matches AS (SELECT * FROM visible WHERE true");
    restrict_categories(&mut query, filter);
    query.push("), page AS (SELECT *, row_number() OVER (ORDER BY ");
    if let Some(direction) = filter.sort_name {
        query.push(match direction {
            SortDirection::Ascending => r#"sort_name COLLATE "pg_unicode_fast", "#,
            SortDirection::Descending => r#"sort_name COLLATE "pg_unicode_fast" DESC, "#,
        });
    }
    if filter.upcoming {
        query.push("premiere_at, ");
    }
    if filter.parent_id.is_some() {
        query.push("collection_position, ");
    }
    query
        .push(
            "parent_index_number, index_number, name, id) AS position
                FROM matches ORDER BY position LIMIT ",
        )
        .push_bind(filter.limit.map(i64::from))
        .push(" OFFSET ")
        .push_bind(i64::from(filter.start_index))
        .push(
            ")
         SELECT counts.total, page.*, video.*
         FROM (SELECT count(*) AS total FROM matches) counts
         LEFT JOIN page ON true
         LEFT JOIN LATERAL gms_video_summary(page.id,page.library_id) video
            ON page.kind IN ('movie','episode')
         ORDER BY page.position",
        );
    page_from_rows(query.build().fetch_all(pool).await?)
}

fn restrict_items(query: &mut QueryBuilder<Postgres>, actor: Uuid, filter: &Filter<'_>) {
    if !filter.ids.is_empty() {
        query
            .push(" AND i.id = ANY(")
            .push_bind(filter.ids)
            .push(")");
    }
    if let Some(series) = filter.series_id {
        query.push(" AND i.series_id = ").push_bind(series);
    }
    if let Some(season) = filter.season_id {
        query.push(" AND i.season_id = ").push_bind(season);
    }
    if !filter.kinds.is_empty() {
        query
            .push(" AND i.kind = ANY(")
            .push_bind(filter.kinds)
            .push(")");
    }
    if let Some(number) = filter.season {
        query
            .push(" AND i.parent_index_number = ")
            .push_bind(number);
    }
    if let Some(parent) = filter.parent_id {
        query.push(" AND (membership.item_id IS NOT NULL OR ");
        if filter.recursive {
            query
                .push_bind(parent)
                .push(" IN (i.parent_id,i.library_id,i.series_id)");
        } else {
            query
                .push("coalesce(i.parent_id,i.library_id) = ")
                .push_bind(parent);
        }
        query.push(")");
    }
    if let Some(term) = filter.search_term {
        query
            .push(r#" AND strpos(casefold(i.name COLLATE "pg_unicode_fast"),casefold("#)
            .push_bind(term)
            .push(r#" COLLATE "pg_unicode_fast")) > 0"#);
    }
    if let Some(favorite) = filter.is_favorite {
        query
            .push(" AND ")
            .push_bind(favorite)
            .push(" = EXISTS (SELECT FROM user_item_data d WHERE d.user_id = ")
            .push_bind(actor)
            .push(" AND d.item_id = i.id AND d.is_favorite)");
    }
    if filter.upcoming {
        query.push(" AND i.kind='episode' AND i.premiere_at >= now()");
    }
}

fn restrict_categories(query: &mut QueryBuilder<Postgres>, filter: &Filter<'_>) {
    if !filter.years.is_empty() {
        query
            .push(" AND production_year = ANY(")
            .push_bind(filter.years)
            .push(")");
    }
    for genres in [filter.genres, filter.genres_by_id.unwrap_or_default()] {
        if genres.is_empty() {
            continue;
        }
        query
            .push(" AND EXISTS (SELECT FROM unnest(genres) g(name) JOIN unnest(")
            .push_bind(genres)
            .push(
                r#") requested(name) ON casefold(g.name COLLATE "pg_unicode_fast")
                 = casefold(requested.name COLLATE "pg_unicode_fast"))"#,
            );
    }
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
