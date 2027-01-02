// SPDX-License-Identifier: AGPL-3.0-or-later

//! Personal item and parent summaries for a single receiving login.

use crate::{
    sessions::Session,
    user_data::{self, UserData},
};
use sqlx::PgPool;
use uuid::Uuid;

pub struct Change {
    pub data: UserData,
    pub children: Option<Children>,
}

pub struct Children {
    pub total: i64,
    pub unplayed: i64,
}

#[derive(sqlx::FromRow)]
struct Scope {
    parent: Uuid,
    library: bool,
    total: i64,
    unplayed: i64,
    own_total: i64,
    own_unplayed: i64,
}

fn library_data(id: Uuid) -> UserData {
    UserData {
        item_id: id,
        key: id.to_string(),
        likes: None,
        is_favorite: false,
        played: false,
        play_count: 0,
        position_ticks: 0,
        runtime_ticks: None,
        last_played_date: None,
    }
}

/// Read the item, its direct parent and visible child counts together. An
/// event queued before a logout or grant change carries no personal data.
pub async fn for_session(pool: &PgPool, actor: &Session, item: Uuid) -> sqlx::Result<Vec<Change>> {
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    // Count each playable title once, irrespective of how many editions
    // or files it has. For TV folders the unit of progress is an episode.
    let scope: Option<Scope> = sqlx::query_as(
        "WITH focus AS (
             SELECT i.id,i.library_id,i.parent_id,i.kind
             FROM sessions s JOIN users u ON u.id=s.user_id
             JOIN gms_available_items($2) i ON i.id=$4
             WHERE s.id=$1 AND s.user_id=$2 AND s.device_id=$3 AND u.enabled
               AND NOT s.admin_browser AND s.revoked_at IS NULL
               AND s.expires_at>statement_timestamp()
         ), children AS (
             SELECT coalesce(i.parent_id,i.library_id) AS parent,
                    i.parent_id IS NULL AS library, d.played IS NOT TRUE AS unseen,
                    CASE i.kind WHEN 'series' THEN season.parent_id=i.id
                                WHEN 'season' THEN leaf.parent_id=i.id
                                ELSE false END AS own
             FROM focus i
             JOIN gms_available_items($2) leaf ON leaf.library_id=i.library_id
             LEFT JOIN items season ON season.id=leaf.parent_id
             LEFT JOIN user_item_data d ON d.user_id=$2 AND d.item_id=leaf.id
             WHERE leaf.kind IN ('movie','episode')
               AND CASE i.kind WHEN 'episode' THEN leaf.parent_id=i.parent_id
                               WHEN 'season' THEN season.parent_id=i.parent_id
                               ELSE true END
         )
         SELECT parent, library, count(*) AS total, count(*) FILTER (WHERE unseen) AS unplayed,
                count(*) FILTER (WHERE own) AS own_total,
                count(*) FILTER (WHERE own AND unseen) AS own_unplayed
         FROM children GROUP BY parent, library",
    )
    .bind(actor.id)
    .bind(actor.user_id)
    .bind(actor.device_id)
    .bind(item)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(scope) = scope else {
        return Ok(Vec::new());
    };
    let ids = [item, scope.parent];
    let requested = if scope.library { &ids[..1] } else { &ids[..] };
    let mut rows = user_data::read(&mut tx, actor.user_id, requested).await?;
    tx.commit().await?;
    let Some(index) = rows.iter().position(|row| row.item_id == item) else {
        return Ok(Vec::new());
    };
    let data = rows.swap_remove(index);
    let parent = if scope.library {
        library_data(scope.parent)
    } else {
        rows.pop().ok_or(sqlx::Error::RowNotFound)?
    };
    Ok(vec![
        Change {
            data,
            children: (scope.own_total > 0).then_some(Children {
                total: scope.own_total,
                unplayed: scope.own_unplayed,
            }),
        },
        Change {
            data: parent,
            children: Some(Children {
                total: scope.total,
                unplayed: scope.unplayed,
            }),
        },
    ])
}
