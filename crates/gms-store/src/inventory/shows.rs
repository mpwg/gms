// SPDX-License-Identifier: AGPL-3.0-or-later

//! Seasons and episodes visible to an authenticated application key.

use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Season {
    pub id: Uuid,
    pub name: String,
    pub number: i32,
    pub series_id: Uuid,
    pub series_name: String,
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Episode {
    pub id: Uuid,
    pub name: String,
    pub number: i32,
    pub series_id: Uuid,
    pub series_name: String,
    pub season_id: Uuid,
    pub season_name: String,
    pub season_number: i32,
    pub tvdb: Option<String>,
}

/// List each season once when at least one of its episodes is available.
pub async fn seasons(pool: &PgPool, key: i64, series: Uuid) -> sqlx::Result<Vec<Season>> {
    sqlx::query_as(
        "SELECT s.id,s.name,s.index_number AS number,i.id AS series_id,i.name AS series_name
         FROM items i JOIN catalog_key_grants g ON g.library_id=i.library_id
         JOIN items s ON s.parent_id=i.id AND s.kind='season'
         WHERE g.key_id=$1 AND i.id=$2 AND i.kind='series'
           AND EXISTS (
               SELECT FROM items e JOIN editions d ON d.item_id=e.id
               JOIN gms_active_files a ON a.edition_id=d.id
               JOIN media_files f ON f.id=a.file_id AND f.available AND NOT f.needs_review
               WHERE e.parent_id=s.id AND e.kind='episode'
           )
         ORDER BY s.index_number,s.id",
    )
    .bind(key)
    .bind(series)
    .fetch_all(pool)
    .await
}

/// Restrict the optional season to this exact series. A shared file can
/// serve several episodes, each with its own public TVDB identifier.
pub async fn episodes(
    pool: &PgPool,
    key: i64,
    series: Uuid,
    season: Option<Uuid>,
) -> sqlx::Result<Vec<Episode>> {
    sqlx::query_as(
        r#"SELECT e.id,e.name,e.index_number AS number,i.id AS series_id,i.name AS series_name,
                  s.id AS season_id,s.name AS season_name,s.index_number AS season_number,
                  (SELECT min(external_id) FROM external_ids
                   WHERE item_id=e.id AND lower(source COLLATE "C")='tvdb'
                   HAVING count(DISTINCT external_id COLLATE "C")=1
                      AND min(external_id) ~ '^[1-9][0-9]{0,9}$'
                      AND pg_input_is_valid(min(external_id),'integer')) AS tvdb
           FROM items i JOIN catalog_key_grants g ON g.library_id=i.library_id
           JOIN items s ON s.parent_id=i.id AND s.kind='season'
           JOIN items e ON e.parent_id=s.id AND e.kind='episode'
           WHERE g.key_id=$1 AND i.id=$2 AND i.kind='series'
             AND ($3::uuid IS NULL OR s.id=$3)
             AND EXISTS (
                 SELECT FROM editions d JOIN gms_active_files a ON a.edition_id=d.id
                 JOIN media_files f ON f.id=a.file_id AND f.available AND NOT f.needs_review
                 WHERE d.item_id=e.id
             )
           ORDER BY s.index_number,e.index_number,e.id"#,
    )
    .bind(key)
    .bind(series)
    .bind(season)
    .fetch_all(pool)
    .await
}
