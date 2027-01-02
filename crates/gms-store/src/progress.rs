// SPDX-License-Identifier: AGPL-3.0-or-later

//! Playback reports bound to the authenticated account and login session.

use crate::slots::{self, Request};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool, types::Json};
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

/// Only a stop that transitions active playback to stopped signals a user data change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    Updated,
    Unchanged,
    Rejected,
}

impl StopOutcome {
    fn accepted(self) -> bool {
        self != Self::Rejected
    }

    fn unchanged_if(accepted: bool) -> Self {
        if accepted {
            Self::Unchanged
        } else {
            Self::Rejected
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlayMethod {
    #[serde(alias = "directplay")]
    DirectPlay,
    #[serde(alias = "directstream")]
    DirectStream,
    #[serde(alias = "transcode")]
    Transcode,
}

/// Client observations only. These flags never grant access to a file
/// or select a format or transcoder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct PlayerState {
    #[serde(alias = "canSeek")]
    pub can_seek: bool,
    #[serde(alias = "isPaused")]
    pub is_paused: bool,
    #[serde(alias = "isMuted")]
    pub is_muted: bool,
    #[serde(alias = "playMethod", skip_serializing_if = "Option::is_none")]
    pub play_method: Option<PlayMethod>,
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

pub(crate) async fn binding(
    db: &mut PgConnection,
    request: Request,
    id: Uuid,
    edition: Uuid,
    create: bool,
) -> sqlx::Result<Option<(String, Option<i64>)>> {
    if id.is_nil() {
        return Ok(None);
    }
    if create {
        // A client may supply its own ID instead of using a reservation.
        sqlx::query(
            "INSERT INTO playback_sessions(id, user_id, session_id, item_id)
             VALUES ($1,$2,$3,$4) ON CONFLICT (id) DO NOTHING",
        )
        .bind(id)
        .bind(request.actor)
        .bind(request.session_id)
        .bind(request.item_id)
        .execute(&mut *db)
        .await?;
    }
    sqlx::query_as(
        "SELECT state, position_ticks FROM playback_sessions WHERE id = $1 AND user_id = $2
           AND session_id = $3 AND item_id = $4
           AND (state = 'reserved' OR (edition_id = $5 AND file_id = $6))
         FOR UPDATE",
    )
    .bind(id)
    .bind(request.actor)
    .bind(request.session_id)
    .bind(request.item_id)
    .bind(edition)
    .bind(request.file_id)
    .fetch_optional(db)
    .await
}

/// A report with a known playback ID can be replayed after its stop.
/// Reports without an ID require a unique live Direct Play slot.
pub async fn report(
    pool: &PgPool,
    request: impl Into<Request>,
    event: Event,
) -> sqlx::Result<bool> {
    report_player(pool, request.into(), event, PlayerState::default()).await
}

/// Persist flags and position together, subject to the same slot and
/// source checks as the playback event.
pub async fn report_player(
    pool: &PgPool,
    request: Request,
    event: Event,
    player: PlayerState,
) -> sqlx::Result<bool> {
    apply_report(pool, request, event, player, false)
        .await
        .map(StopOutcome::accepted)
}

/// A server-side presentation already binds the concrete source to the
/// authenticated login. It can be cancelled even before its first GET.
pub async fn stop_selected(
    pool: &PgPool,
    play: Playback,
    ticks: Option<i64>,
) -> sqlx::Result<bool> {
    stop_outcome(pool, play.into(), ticks, PlayerState::default(), true)
        .await
        .map(StopOutcome::accepted)
}

/// Set `selected` only after verifying that the server-side presentation
/// belongs to this login and binds this exact source and playback ID.
pub async fn stop_outcome(
    pool: &PgPool,
    request: Request,
    ticks: Option<i64>,
    player: PlayerState,
    selected: bool,
) -> sqlx::Result<StopOutcome> {
    apply_report(pool, request, Event::Stop(ticks), player, selected).await
}

async fn apply_report(
    pool: &PgPool,
    request: Request,
    event: Event,
    player: PlayerState,
    selected: bool,
) -> sqlx::Result<StopOutcome> {
    let position = match event {
        Event::Start(Some(0)) => None,
        Event::Start(ticks) | Event::Stop(ticks) => ticks,
        Event::Progress(ticks) => Some(ticks),
    };
    if request.play_session_id.is_some_and(|id| id.is_nil())
        || position.is_some_and(|ticks| ticks < 0)
    {
        return Ok(StopOutcome::Rejected);
    }
    let mut tx = pool.begin().await?;
    let start = matches!(event, Event::Start(_));
    let Some(cut) = slots::authorize(&mut tx, request, start).await? else {
        return Ok(StopOutcome::Rejected);
    };
    let edition = cut.id;
    let stop = matches!(event, Event::Stop(_));
    let play = match request.playback() {
        Some(play) => play,
        None => {
            let Some(play_session_id) =
                slots::implicit_id(&mut tx, request, edition, start).await?
            else {
                return Ok(StopOutcome::Rejected);
            };
            request.with_id(play_session_id)
        }
    };
    let Some((state, previous)) =
        binding(&mut tx, request, play.play_session_id, edition, start).await?
    else {
        return Ok(StopOutcome::Rejected);
    };
    match (state.as_str(), start) {
        ("reserved" | "superseded", false) if stop => {
            // Direct Play can end before the first start report. A superseded
            // writer must only close its own slot, never update the position.
            let closed = slots::close(&mut tx, play).await?;
            if selected && state == "reserved" {
                sqlx::query(
                    "UPDATE playback_sessions SET state='stopped',edition_id=$2,file_id=$3,
                    last_seen_at=clock_timestamp() WHERE id=$1",
                )
                .bind(play.play_session_id)
                .bind(edition)
                .bind(play.file_id)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            return Ok(StopOutcome::unchanged_if(
                closed || selected || state == "superseded",
            ));
        }
        ("reserved", false) => return Ok(StopOutcome::Rejected),
        ("reserved", true) => {
            let admitted = if request.play_session_id.is_none() {
                slots::adopt(&mut tx, play.play_session_id).await?
            } else {
                slots::start(&mut tx, play, edition).await?
            };
            if !admitted {
                return Ok(StopOutcome::Rejected);
            }
            sqlx::query(
                "UPDATE playback_sessions SET state = 'superseded'
                 WHERE user_id = $1 AND edition_id = $2 AND state = 'active'",
            )
            .bind(play.actor)
            .bind(edition)
            .execute(&mut *tx)
            .await?;
        }
        ("active", _) => {
            if !slots::activity(&mut tx, play.play_session_id, play.file_id, stop).await? {
                return Ok(StopOutcome::Rejected);
            }
            if start {
                tx.commit().await?;
                return Ok(StopOutcome::Unchanged);
            }
        }
        _ => return Ok(StopOutcome::unchanged_if(!start)),
    }
    let (state, action) = if stop {
        (
            "stopped",
            stop_action(position.or(previous), cut.duration_ns),
        )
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
            reset_resume = $6, reported_state = $7
         WHERE id = $1",
    )
    .bind(play.play_session_id)
    .bind(edition)
    .bind(play.file_id)
    .bind(state)
    .bind(position)
    .bind(action != StopAction::Resume)
    .bind(Json(player))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StopOutcome::Updated)
}

pub async fn ping(
    pool: &PgPool,
    actor: Uuid,
    session_id: Uuid,
    play_session_id: Uuid,
) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    slots::lock(&mut tx, actor).await?;
    let file = sqlx::query_scalar(
        "UPDATE playback_sessions p SET last_seen_at = clock_timestamp()
         FROM sessions s JOIN gms_readable_libraries($1) l ON true
         JOIN media_files f ON f.library_id = l.id
         JOIN gms_active_files a ON a.file_id = f.id
         WHERE s.user_id = $1 AND s.id = $2 AND s.revoked_at IS NULL AND s.expires_at > clock_timestamp()
           AND p.id = $3 AND p.session_id = s.id AND p.file_id = f.id AND p.state = 'active'
           AND p.edition_id = a.edition_id
           AND f.available AND NOT f.needs_review RETURNING p.file_id",
    )
    .bind(actor)
    .bind(session_id)
    .bind(play_session_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(file) = file else { return Ok(false) };
    if !slots::activity(&mut tx, play_session_id, file, false).await? {
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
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
