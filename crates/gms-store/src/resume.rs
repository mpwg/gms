// SPDX-License-Identifier: AGPL-3.0-or-later

//! Resume pages for the current account, with one result per edition.

use sqlx::{FromRow, PgPool, Row};
use uuid::Uuid;

use crate::{browse::Entry, user_data::UserData};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum VideoKinds {
    #[default]
    Both,
    Movies,
    Episodes,
    Neither,
}

impl VideoKinds {
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Both => &["movie", "episode"],
            Self::Movies => &["movie"],
            Self::Episodes => &["episode"],
            Self::Neither => &[],
        }
    }
}

#[derive(Debug, Default)]
pub struct Filter<'a> {
    pub parent_id: Option<Uuid>,
    pub search_term: Option<&'a str>,
    pub kinds: VideoKinds,
    pub start_index: u32,
    pub limit: Option<u32>,
}

#[derive(Debug, Default)]
pub struct Page {
    pub total: i64,
    pub items: Vec<ResumeItem>,
}

#[derive(Debug, sqlx::FromRow)]
pub struct ResumeItem {
    #[sqlx(flatten)]
    pub entry: Entry,
    #[sqlx(flatten)]
    pub data: UserData,
    pub edition_id: Uuid,
    pub file_id: Uuid,
    pub container: String,
}

/// Count and read from one snapshot. A left join keeps the count available
/// even when the requested page is empty.
pub async fn page(pool: &PgPool, actor: Uuid, filter: &Filter<'_>) -> sqlx::Result<Page> {
    let rows = sqlx::query(
        r#"WITH matches AS (
             SELECT i.*, p.item_id, p.edition_id, p.file_id, p.position_ticks, p.confirmation,
                    f.duration_ns / 100 AS runtime_ticks, gms_resume_container(f.relative_path) AS container
             FROM gms_current_positions($1, '{}'::uuid[]) p
             JOIN gms_catalog_entries($1) i ON i.id = p.item_id
             JOIN media_files f ON f.id = p.file_id
             WHERE p.position_ticks > 0
               AND ($2::uuid IS NULL OR $2 IN (i.library_id, i.series_id, i.parent_id))
               AND ($3::text IS NULL OR strpos(casefold(i.name COLLATE "pg_unicode_fast"),
                                              casefold($3 COLLATE "pg_unicode_fast")) > 0)
               AND i.kind = ANY($4::text[])
         ), page AS (
             SELECT * FROM matches ORDER BY confirmation DESC LIMIT $5 OFFSET $6
         )
         SELECT counts.total, page.*,
                coalesce(d.is_favorite, false) AS is_favorite,
                coalesce(d.played, false) AS played,
                coalesce(d.play_count, 0) AS play_count,
                to_char(d.last_played_at AT TIME ZONE 'UTC',
                        'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS last_played_date
         FROM (SELECT count(*) AS total FROM matches) counts
         LEFT JOIN page ON true
         LEFT JOIN user_item_data d ON d.user_id = $1 AND d.item_id = page.item_id
         ORDER BY page.confirmation DESC"#,
    )
    .bind(actor)
    .bind(filter.parent_id)
    .bind(filter.search_term)
    .bind(filter.kinds.names())
    .bind(filter.limit.map(i64::from))
    .bind(i64::from(filter.start_index))
    .fetch_all(pool)
    .await?;
    let mut result = Page {
        total: 0,
        items: Vec::with_capacity(rows.len()),
    };
    for row in rows {
        result.total = row.try_get("total")?;
        if row.try_get::<Option<Uuid>, _>("id")?.is_some() {
            result.items.push(ResumeItem::from_row(&row)?);
        }
    }
    Ok(result)
}
