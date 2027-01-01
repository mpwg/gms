// SPDX-License-Identifier: AGPL-3.0-or-later

//! Catalog item counts for the authenticated viewer.

use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Counts {
    pub movies: i64,
    pub series: i64,
    pub episodes: i64,
    /// Also includes seasons and, unless favorites only, readable library folders.
    pub total: i64,
}

pub async fn load(pool: &PgPool, actor: Uuid, favorite: Option<bool>) -> sqlx::Result<Counts> {
    sqlx::query_as(
        "SELECT count(*) FILTER (WHERE i.kind='movie') AS movies,
                count(*) FILTER (WHERE i.kind='series') AS series,
                count(*) FILTER (WHERE i.kind='episode') AS episodes,
                count(*) + (SELECT count(*) FROM gms_readable_libraries($1)
                            WHERE $2::boolean IS NOT TRUE) AS total
         FROM gms_available_items($1) i
         WHERE $2 IS NULL OR $2 = EXISTS (
             SELECT FROM user_item_data d
             WHERE d.user_id=$1 AND d.item_id=i.id AND d.is_favorite
         )",
    )
    .bind(actor)
    .bind(favorite)
    .fetch_one(pool)
    .await
}
