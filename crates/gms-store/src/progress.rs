// SPDX-License-Identifier: AGPL-3.0-or-later

//! Playback reports bound to the authenticated account and login session.

use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
pub struct Playback {
    pub actor: Uuid,
    pub session_id: Uuid,
    pub play_session_id: Uuid,
    pub item_id: Uuid,
    pub file_id: Uuid,
}

#[derive(Clone, Copy, Debug)]
pub enum Event {
    Start(Option<i64>),
    Progress(i64),
    Stop(Option<i64>),
}

#[derive(PartialEq, Eq)]
enum StopAction {
    Resume,
    Reset,
    Played,
}

// Jellyfin 12.4.0 defaults. Unknown lengths retain the confirmed position.
// Compare 100 ns ticks against nanoseconds without rounding or overflowing i64.
fn stop_action(position_ticks: Option<i64>, duration_ns: Option<i64>) -> StopAction {
    let (Some(ticks), Some(ns)) = (position_ticks, duration_ns.filter(|n| *n > 0)) else {
        return StopAction::Resume;
    };
    let scaled = i128::from(ticks) * 100 * 100;
    if scaled < i128::from(ns) * 5 {
        StopAction::Reset
    } else if ns < 300_000_000_000 || scaled >= i128::from(ns) * 90 {
        StopAction::Played
    } else {
        StopAction::Resume
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct Position {
    pub item_id: Uuid,
    pub file_id: Uuid,
    pub edition_id: Uuid,
    pub position_ticks: i64,
}

/// Bind an ID issued by PlaybackInfo before the client selects a file.
pub async fn reserve(
    pool: &PgPool,
    actor: Uuid,
    session_id: Uuid,
    item_id: Uuid,
) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "INSERT INTO playback_sessions(user_id, session_id, item_id)
         SELECT s.user_id, s.id, i.id FROM sessions s
         JOIN gms_readable_libraries($1) l ON true
         JOIN items i ON i.library_id = l.id
         WHERE s.user_id = $1 AND s.id = $2 AND s.revoked_at IS NULL AND s.expires_at > now()
           AND i.id = $3 AND EXISTS (
               SELECT FROM editions e JOIN gms_active_files ef ON ef.edition_id = e.id
               JOIN media_files f ON f.id = ef.file_id
               WHERE e.item_id = i.id AND f.available AND NOT f.needs_review
           )
         RETURNING id",
    )
    .bind(actor)
    .bind(session_id)
    .bind(item_id)
    .fetch_one(pool)
    .await
}

/// Reject invalid reports. Repeats and late reports from the original playback
/// are acknowledged without moving the saved position.
pub async fn report(pool: &PgPool, play: Playback, event: Event) -> sqlx::Result<bool> {
    let position = match event {
        Event::Start(Some(0)) => None,
        Event::Start(ticks) | Event::Stop(ticks) => ticks,
        Event::Progress(ticks) => Some(ticks),
    };
    if play.play_session_id.is_nil() || position.is_some_and(|ticks| ticks < 0) {
        return Ok(false);
    }

    let mut tx = pool.begin().await?;
    // Serialize competing starts and reports on the cut. A scan updates file
    // metadata independently. One file can belong to multiple episodes.
    let cuts: Vec<(Uuid, Option<i64>)> = sqlx::query_as(
        "SELECT e.id, f.duration_ns FROM sessions s
         JOIN gms_readable_libraries($1) l ON true
         JOIN editions e ON e.library_id = l.id
         JOIN gms_active_files ef ON ef.edition_id = e.id
         JOIN media_files f ON f.id = ef.file_id
         WHERE s.user_id = $1 AND s.id = $2 AND s.revoked_at IS NULL AND s.expires_at > now()
           AND e.item_id = $3 AND f.id = $4 AND f.available AND NOT f.needs_review
         ORDER BY e.id FOR NO KEY UPDATE OF e FOR SHARE OF s, ef",
    )
    .bind(play.actor)
    .bind(play.session_id)
    .bind(play.item_id)
    .bind(play.file_id)
    .fetch_all(&mut *tx)
    .await?;
    let [(edition, duration)] = cuts.as_slice() else {
        return Ok(false);
    };

    let start = matches!(event, Event::Start(_));
    if start {
        // A client may supply its own ID instead of using a reservation.
        sqlx::query(
            "INSERT INTO playback_sessions(id, user_id, session_id, item_id)
             VALUES ($1,$2,$3,$4) ON CONFLICT (id) DO NOTHING",
        )
        .bind(play.play_session_id)
        .bind(play.actor)
        .bind(play.session_id)
        .bind(play.item_id)
        .execute(&mut *tx)
        .await?;
    }
    let playback: Option<(String, Option<i64>)> = sqlx::query_as(
        "SELECT state, position_ticks FROM playback_sessions WHERE id = $1 AND user_id = $2
           AND session_id = $3 AND item_id = $4
           AND (state = 'reserved' OR (edition_id = $5 AND file_id = $6))
         FOR UPDATE",
    )
    .bind(play.play_session_id)
    .bind(play.actor)
    .bind(play.session_id)
    .bind(play.item_id)
    .bind(edition)
    .bind(play.file_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((state, previous)) = playback else {
        return Ok(false);
    };
    match (state.as_str(), start) {
        ("reserved", false) => return Ok(false),
        ("reserved", true) => {
            sqlx::query(
                "UPDATE playback_sessions SET state = 'superseded'
                 WHERE user_id = $1 AND edition_id = $2 AND state = 'active'",
            )
            .bind(play.actor)
            .bind(edition)
            .execute(&mut *tx)
            .await?;
        }
        ("active", false) => {}
        _ => return Ok(true),
    }
    let (state, action) = if matches!(event, Event::Stop(_)) {
        ("stopped", stop_action(position.or(previous), *duration))
    } else {
        ("active", StopAction::Resume)
    };
    // Serialize the history change with manual resets before allocating
    // a position. A reset that waits for this writer must also supersede
    // its position. The whole update commits as one transaction.
    if start {
        // Only the reserved -> active transition reaches this point for a
        // start. A duplicate notification cannot increment the counter.
        sqlx::query(
            "INSERT INTO user_item_data AS d(user_id,item_id,play_count,last_played_at)
             VALUES ($1,$2,1,clock_timestamp())
             ON CONFLICT (user_id,item_id) DO UPDATE SET
               play_count = least(d.play_count,2147483646) + 1,
               last_played_at = excluded.last_played_at",
        )
        .bind(play.actor)
        .bind(play.item_id)
        .execute(&mut *tx)
        .await?;
    } else if action == StopAction::Played {
        sqlx::query(
            "INSERT INTO user_item_data AS d(user_id,item_id,play_count,played,last_played_at)
             VALUES ($1,$2,1,true,clock_timestamp())
             ON CONFLICT (user_id,item_id) DO UPDATE SET played=true,
               play_count = greatest(d.play_count,1),
               last_played_at = coalesce(d.last_played_at,excluded.last_played_at)",
        )
        .bind(play.actor)
        .bind(play.item_id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE playback_sessions SET edition_id = $2, file_id = $3, state = $4,
            last_seen_at = clock_timestamp(), position_ticks = coalesce($5, position_ticks),
            confirmation = CASE WHEN $5 IS NULL THEN confirmation
                                ELSE nextval('playback_confirmation') END,
            reset_resume = $6
         WHERE id = $1",
    )
    .bind(play.play_session_id)
    .bind(edition)
    .bind(play.file_id)
    .bind(state)
    .bind(position)
    .bind(action != StopAction::Resume)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn ping(
    pool: &PgPool,
    actor: Uuid,
    session_id: Uuid,
    play_session_id: Uuid,
) -> sqlx::Result<bool> {
    let result = sqlx::query(
        "UPDATE playback_sessions p SET last_seen_at = clock_timestamp()
         FROM sessions s JOIN gms_readable_libraries($1) l ON true
         JOIN media_files f ON f.library_id = l.id
         JOIN gms_active_files a ON a.file_id = f.id
         WHERE s.user_id = $1 AND s.id = $2 AND s.revoked_at IS NULL AND s.expires_at > now()
           AND p.id = $3 AND p.session_id = s.id AND p.file_id = f.id AND p.state = 'active'
           AND p.edition_id = a.edition_id
           AND f.available AND NOT f.needs_review",
    )
    .bind(actor)
    .bind(session_id)
    .bind(play_session_id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// The latest positive resume point per edition, newest confirmation first.
pub async fn resume(pool: &PgPool, actor: Uuid) -> sqlx::Result<Vec<Position>> {
    positions(pool, actor, None).await
}

/// The most recently confirmed position for this item, including a reset to zero.
pub async fn last(pool: &PgPool, actor: Uuid, item_id: Uuid) -> sqlx::Result<Option<Position>> {
    Ok(positions(pool, actor, Some(item_id))
        .await?
        .into_iter()
        .next())
}

async fn positions(
    pool: &PgPool,
    actor: Uuid,
    item_id: Option<Uuid>,
) -> sqlx::Result<Vec<Position>> {
    sqlx::query_as(
        "SELECT * FROM gms_current_positions($1, $2)
         WHERE cardinality($2) > 0 OR position_ticks > 0 ORDER BY confirmation DESC",
    )
    .bind(actor)
    .bind(item_id.as_slice())
    .fetch_all(pool)
    .await
}
