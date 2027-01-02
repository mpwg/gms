// SPDX-License-Identifier: AGPL-3.0-or-later

//! Personal state scoped to the signed-in account and its visible catalog.

use sqlx::{PgConnection, PgPool, Postgres, postgres::PgArguments, query::Query};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct UserData {
    pub item_id: Uuid,
    /// Jellyfin user-data key. Resume pages use the edition ID instead.
    pub key: String,
    pub likes: Option<bool>,
    pub is_favorite: bool,
    pub played: bool,
    pub play_count: i32,
    pub position_ticks: i64,
    pub runtime_ticks: Option<i64>,
    pub last_played_date: Option<String>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Update {
    pub is_favorite: Option<bool>,
    pub played: Option<bool>,
}

pub async fn get(pool: &PgPool, actor: Uuid, item_id: Uuid) -> sqlx::Result<Option<UserData>> {
    Ok(for_items(pool, actor, &[item_id]).await?.pop())
}

pub async fn for_items(pool: &PgPool, actor: Uuid, ids: &[Uuid]) -> sqlx::Result<Vec<UserData>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    read(&mut *pool.acquire().await?, actor, ids).await
}

pub(crate) async fn read(
    db: &mut PgConnection,
    actor: Uuid,
    ids: &[Uuid],
) -> sqlx::Result<Vec<UserData>> {
    // concat skips absent season and episode numbers. Keep the full width of
    // longer numbers because lpad truncates values wider than its target.
    sqlx::query_as(
        r#"WITH latest AS (
             SELECT DISTINCT ON (item_id) item_id, position_ticks, file_id
             FROM gms_current_positions($1, $2) ORDER BY item_id, confirmation DESC
         )
         SELECT i.id AS item_id,
                concat(coalesce(season.parent_id, i.parent_id, i.id),
                       lpad(season.index_number::text, greatest(3, length(season.index_number::text)), '0'),
                       lpad(i.index_number::text, greatest(3, length(i.index_number::text)), '0')) AS key,
                d.likes, coalesce(d.is_favorite, false) AS is_favorite,
                coalesce(d.play_count, 0) AS play_count, coalesce(d.played, false) AS played,
                to_char(d.last_played_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS last_played_date,
                f.duration_ns / 100 AS runtime_ticks,
                coalesce(p.position_ticks, 0) AS position_ticks
         FROM gms_available_items($1) i
         LEFT JOIN items season ON i.kind = 'episode' AND season.id = i.parent_id
         LEFT JOIN user_item_data d ON d.user_id = $1 AND d.item_id = i.id
         LEFT JOIN latest p ON p.item_id = i.id
         LEFT JOIN media_files f ON f.id=p.file_id
         WHERE i.id = ANY($2)"#,
    )
    .bind(actor)
    .bind(ids)
    .fetch_all(db)
    .await
}

/// Set a personal rating or clear it without creating an empty history row.
pub async fn rate(
    pool: &PgPool,
    actor: Uuid,
    item_id: Uuid,
    likes: Option<bool>,
) -> sqlx::Result<Option<UserData>> {
    let change = if let Some(likes) = likes {
        sqlx::query(
            "INSERT INTO user_item_data(user_id,item_id,likes)
             SELECT $1,id,$3 FROM gms_available_items($1) WHERE id=$2
             ON CONFLICT (user_id,item_id) DO UPDATE SET likes=excluded.likes",
        )
        .bind(actor)
        .bind(item_id)
        .bind(likes)
    } else {
        // An already clear rating is a successful read, even without a history row.
        let current = get(pool, actor, item_id).await?;
        if current.as_ref().is_none_or(|data| data.likes.is_none()) {
            return Ok(current);
        }
        sqlx::query(
            "UPDATE user_item_data SET likes=NULL
             WHERE user_id=$1 AND item_id=$2
               AND EXISTS (SELECT FROM gms_available_items($1) WHERE id=$2)",
        )
        .bind(actor)
        .bind(item_id)
    };
    save(pool, actor, item_id, change).await
}

pub async fn update(
    pool: &PgPool,
    actor: Uuid,
    item_id: Uuid,
    patch: Update,
) -> sqlx::Result<Option<UserData>> {
    // Both watched actions reset older resume points. Changing only a favorite
    // must not change a position or a play count.
    // On conflict allocate the reset marker after acquiring the row. The
    // insert candidate can predate a start that was in flight at that time.
    let change = sqlx::query(
        "INSERT INTO user_item_data AS d(user_id,item_id,is_favorite,played,play_count,last_played_at,reset_confirmation)
         SELECT $1, i.id, coalesce($3, false), coalesce($4,false), CASE WHEN $4 THEN 1 ELSE 0 END,
                CASE WHEN $4 THEN clock_timestamp() END,
                CASE WHEN $4 IS NOT NULL THEN nextval('playback_confirmation') END
         FROM gms_available_items($1) i WHERE i.id = $2
         ON CONFLICT (user_id, item_id) DO UPDATE SET
           is_favorite = coalesce($3, d.is_favorite),
           played = coalesce($4, d.played),
           last_played_at = CASE WHEN $4 IS NULL THEN d.last_played_at
                                 WHEN $4 THEN coalesce(d.last_played_at,excluded.last_played_at) END,
           reset_confirmation = CASE WHEN $4 IS NULL THEN d.reset_confirmation
                                     ELSE nextval('playback_confirmation') END,
           play_count = CASE WHEN $4 IS NULL THEN d.play_count
                             WHEN $4 THEN greatest(d.play_count, 1) ELSE 0 END",
    )
    .bind(actor).bind(item_id).bind(patch.is_favorite).bind(patch.played);
    save(pool, actor, item_id, change).await
}

async fn save(
    pool: &PgPool,
    actor: Uuid,
    item_id: Uuid,
    change: Query<'_, Postgres, PgArguments>,
) -> sqlx::Result<Option<UserData>> {
    let mut tx = pool.begin().await?;
    if change.execute(&mut *tx).await?.rows_affected() == 0 {
        return Ok(None);
    }
    // The grant may have been revoked while the write waited for the history row.
    let Some(result) = read(&mut tx, actor, &[item_id]).await?.pop() else {
        return Ok(None);
    };
    tx.commit().await?;
    Ok(Some(result))
}

pub async fn favorites(pool: &PgPool, actor: Uuid) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT i.id FROM gms_catalog_entries($1) i
         JOIN user_item_data d ON d.item_id = i.id AND d.user_id = $1
         WHERE d.is_favorite ORDER BY i.name, i.id",
    )
    .bind(actor)
    .fetch_all(pool)
    .await
}
