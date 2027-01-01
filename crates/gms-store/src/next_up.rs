// SPDX-License-Identifier: AGPL-3.0-or-later

//! Select one available episode per started series, scoped to the current account.

use sqlx::PgPool;
use uuid::Uuid;

use crate::browse::{Page, page_from_rows};

#[derive(Debug)]
pub struct Filter {
    pub series_id: Option<Uuid>,
    pub parent_id: Option<Uuid>,
    pub start_index: u32,
    pub limit: Option<u32>,
    pub include_resumable: bool,
    pub include_rewatching: bool,
    pub count: bool,
}

/// An explicit series request can start a show. The general list only
/// contains shows with activity by this account. Count after selecting a
/// single episode per show, before pagination, even for an empty page.
pub async fn episodes(pool: &PgPool, actor: Uuid, filter: &Filter) -> sqlx::Result<Page> {
    let rows = sqlx::query(
        "WITH positions AS (
             SELECT DISTINCT ON (item_id) item_id, position_ticks, confirmation
             FROM gms_current_positions($1, '{}'::uuid[])
             ORDER BY item_id, confirmation DESC
         ), episodes AS (
             SELECT e.*,
                    coalesce(d.play_count,0) > 0 AS played,
                    coalesce(p.position_ticks,0) > 0 AS resumable, p.confirmation,
                    max(greatest(d.reset_confirmation, p.confirmation)) OVER show AS activity,
                    bool_or(coalesce(d.play_count,0) > 0 OR coalesce(p.position_ticks,0) > 0)
                        OVER show AS started
             FROM gms_catalog_entries($1) e
             LEFT JOIN user_item_data d ON d.item_id = e.id AND d.user_id = $1
             LEFT JOIN positions p ON p.item_id = e.id
             WHERE e.kind = 'episode' AND ($2::uuid IS NULL OR e.series_id = $2)
             WINDOW show AS (PARTITION BY e.series_id)
         ), chosen AS (
             SELECT DISTINCT ON (series_id) * FROM episodes
             WHERE (started OR $2 IS NOT NULL) AND (NOT played OR ($3 AND resumable))
             ORDER BY series_id, resumable DESC, CASE WHEN resumable THEN confirmation END DESC,
                      parent_index_number, index_number, id
         ), candidates AS (
             SELECT * FROM chosen WHERE ($4 OR NOT resumable)
               AND ($5::uuid IS NULL OR $5 IN (library_id, series_id, season_id))
         ), page AS (
             SELECT * FROM candidates
             ORDER BY activity DESC NULLS LAST, series_name, series_id LIMIT $6 OFFSET $7
         )
         SELECT counts.total, page.*
         FROM (SELECT CASE WHEN $8 THEN (SELECT count(*) FROM candidates) ELSE 0 END AS total) counts
         LEFT JOIN page ON true ORDER BY page.activity DESC NULLS LAST, page.series_name, page.series_id",
    )
    .bind(actor)
    .bind(filter.series_id)
    .bind(filter.include_rewatching)
    .bind(filter.include_resumable)
    .bind(filter.parent_id)
    .bind(filter.limit.map(i64::from))
    .bind(i64::from(filter.start_index))
    .bind(filter.count)
    .fetch_all(pool)
    .await?;
    page_from_rows(rows)
}
