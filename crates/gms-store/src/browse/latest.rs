// SPDX-License-Identifier: AGPL-3.0-or-later

//! The latest imports in a viewer's readable libraries.

use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
pub struct Recent {
    #[sqlx(flatten)]
    pub entry: super::Entry,
    pub child_count: Option<i64>,
}

/// Apply viewer preferences before limiting distinct titles and grouping episodes.
/// An explicit played filter overrides the default of hiding watched items.
/// A parent-scoped feed ignores library exclusions, shows the series even
/// for one episode and omits the global child count.
pub async fn load(
    pool: &PgPool,
    actor: Uuid,
    filter: &super::Filter<'_>,
    played: Option<bool>,
    group: bool,
) -> sqlx::Result<Vec<Recent>> {
    let kinds = if filter.kinds.is_empty() {
        &["movie", "episode"]
    } else {
        filter.kinds
    };
    // An edition belongs to a movie or episode. The latter also contributes
    // its import date to explicitly requested season and series rows.
    sqlx::query_as(
        r#"WITH recent AS (
             SELECT t.id,t.series,max(f.imported_at) AS latest
             FROM gms_readable_libraries($1) l
             LEFT JOIN user_configuration c ON c.user_id=$1
             JOIN items leaf ON leaf.library_id=l.id
             JOIN editions e ON e.item_id=leaf.id
             JOIN gms_primary_files a ON a.edition_id=e.id
             JOIN media_files f ON f.id=a.file_id AND f.available AND NOT f.needs_review
             LEFT JOIN items season ON season.id=leaf.parent_id
             CROSS JOIN LATERAL (VALUES
                 (leaf.id,leaf.kind,leaf.parent_id,season.parent_id),
                 (leaf.parent_id,'season',season.parent_id,NULL),
                 (season.parent_id,'series',NULL,NULL)
             ) t(id,kind,parent,series)
             WHERE t.id IS NOT NULL AND t.kind=ANY($3::text[])
               AND ($2::uuid IS NULL OR $2 IN (l.id,t.parent,t.series))
               AND ($2 IS NOT NULL OR
                    (c.settings->'LatestItemsExcludes' ? replace(l.id::text,'-','')) IS NOT TRUE)
               AND NOT ($6 AND $2 IS NOT NULL AND t.kind='series')
               AND (($4::boolean IS NULL AND (c.settings->>'HidePlayedInLatest')::boolean IS FALSE)
                    OR coalesce($4,false)=EXISTS (
                        SELECT FROM user_item_data d WHERE d.user_id=$1 AND d.item_id=t.id AND d.played
                    ))
             GROUP BY t.id,t.series
             ORDER BY latest DESC,t.id LIMIT $5
         ), ranked AS (
             SELECT id,series,row_number() OVER (ORDER BY latest DESC,id) AS position,
                    CASE WHEN $6 AND series IS NOT NULL THEN count(*) OVER (PARTITION BY series) END AS siblings
             FROM recent
         ), grouped AS (
             SELECT CASE WHEN siblings>1 OR ($2 IS NOT NULL AND siblings=1)
                         THEN series ELSE id END AS item,
                    min(position) AS position,
                    max(siblings) FILTER (WHERE $2 IS NULL AND siblings>1) AS child_count
             FROM ranked GROUP BY 1
         )
         SELECT i.*,g.child_count,video.*,
                gms_item_sort_name(i.kind,i.index_number,i.parent_index_number,i.name,m.sort_title) AS sort_name,
                coalesce(m.genres,'{}'::text[]) AS genres,
                coalesce(m.year,extract(year FROM i.premiere_at AT TIME ZONE 'UTC')::integer)
                    AS production_year
         FROM grouped g JOIN gms_catalog_entries($1) i ON i.id=g.item
         LEFT JOIN LATERAL gms_video_summary(i.id,i.library_id) video ON i.kind IN ('movie','episode')
         LEFT JOIN LATERAL gms_item_categories(i.id,i.library_id,i.kind) m ON i.kind IN ('movie','series')
         ORDER BY g.position"#,
    )
    .bind(actor)
    .bind(filter.parent_id)
    .bind(kinds)
    .bind(played)
    .bind(i64::from(filter.limit.unwrap_or(20)))
    .bind(group)
    .fetch_all(pool)
    .await
}
