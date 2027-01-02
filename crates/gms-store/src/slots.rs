// SPDX-License-Identifier: AGPL-3.0-or-later

//! Account-wide admission for active playback, independent of login count.

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::progress::Playback;

#[derive(Debug, Clone, Copy)]
pub struct Request {
    pub actor: Uuid,
    pub session_id: Uuid,
    pub item_id: Uuid,
    pub file_id: Uuid,
    pub play_session_id: Option<Uuid>,
}

impl From<Playback> for Request {
    fn from(play: Playback) -> Self {
        Self {
            actor: play.actor,
            session_id: play.session_id,
            item_id: play.item_id,
            file_id: play.file_id,
            play_session_id: Some(play.play_session_id),
        }
    }
}

impl Request {
    pub fn playback(self) -> Option<Playback> {
        self.play_session_id.map(|id| self.with_id(id))
    }

    pub(crate) fn with_id(self, play_session_id: Uuid) -> Playback {
        Playback {
            actor: self.actor,
            session_id: self.session_id,
            item_id: self.item_id,
            file_id: self.file_id,
            play_session_id,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Lease {
    actor: Uuid,
    id: Uuid,
    generation: Uuid,
}

/// Take this transaction-level lock before reading or changing the policy.
pub(crate) async fn lock(db: &mut PgConnection, user: Uuid) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('gms.playback'), hashtext($1::uuid::text))")
        .bind(user)
        .execute(db)
        .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
pub(crate) struct Cut {
    pub id: Uuid,
    pub duration_ns: Option<i64>,
}

/// Serialize on the cut after locking the account. Stopping must not wait
/// for a scan holding the user and file rows.
pub(crate) async fn authorize(
    db: &mut PgConnection,
    request: Request,
    create_binding: bool,
) -> sqlx::Result<Option<Cut>> {
    lock(db, request.actor).await?;
    // A new playback ID needs a foreign-key lock on users. Take it before
    // sharing the session, matching the order of password reset and revocation.
    if create_binding {
        sqlx::query("SELECT id FROM users WHERE id=$1 FOR KEY SHARE")
            .bind(request.actor)
            .execute(&mut *db)
            .await?;
    }
    let mut cuts = sqlx::query_as(
        "SELECT e.id, f.duration_ns FROM sessions s
         JOIN gms_readable_libraries($1) l ON true
         JOIN editions e ON e.library_id = l.id
         JOIN gms_active_files ef ON ef.edition_id = e.id
         JOIN media_files f ON f.id = ef.file_id
         WHERE s.user_id = $1 AND s.id = $2 AND s.revoked_at IS NULL AND s.expires_at > clock_timestamp()
           AND e.item_id = $3 AND f.id = $4 AND f.available AND NOT f.needs_review
         ORDER BY e.id LIMIT 2 FOR NO KEY UPDATE OF e FOR SHARE OF s, ef",
    )
    .bind(request.actor)
    .bind(request.session_id)
    .bind(request.item_id)
    .bind(request.file_id)
    .fetch_all(db)
    .await?;
    Ok(if cuts.len() == 1 { cuts.pop() } else { None })
}

/// Close orphaned leases before counting. A named lease remains as a record
/// that the ID has already been used, even if it never reported a start.
async fn prune(db: &mut PgConnection, actor: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "WITH invalid AS (
           SELECT p.id, p.play_session_id FROM playback_slots p
           WHERE p.user_id=$1 AND p.expires_at IS NOT NULL AND
             (p.expires_at <= clock_timestamp()
              OR (p.downloading AND NOT EXISTS (
                  SELECT FROM users u WHERE u.id=p.user_id AND u.enable_content_downloading
              ))
              OR NOT EXISTS (
               SELECT FROM sessions s JOIN gms_readable_libraries($1) l ON true
               JOIN gms_active_files a ON a.library_id=l.id
               JOIN media_files f ON f.id=a.file_id
               WHERE s.id=p.session_id AND s.revoked_at IS NULL AND s.expires_at>clock_timestamp()
                 AND a.file_id=p.file_id AND a.edition_id=p.edition_id
                 AND f.available AND NOT f.needs_review
             ))
         ), closed AS (
           UPDATE playback_slots p SET expires_at=NULL FROM invalid i
           WHERE p.id=i.id AND i.play_session_id IS NOT NULL
         )
         DELETE FROM playback_slots p USING invalid i WHERE p.id=i.id AND i.play_session_id IS NULL",
    )
    .bind(actor)
    .execute(db)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Existing {
    id: Uuid,
    play_session_id: Option<Uuid>,
    matches: bool,
}

enum Admission {
    Download,
    StartReport,
    Get,
    ExistingGet,
}

pub(crate) async fn start(
    db: &mut PgConnection,
    play: Playback,
    edition: Uuid,
) -> sqlx::Result<bool> {
    Ok(claim(db, play.into(), edition, Admission::StartReport)
        .await?
        .is_some())
}

/// Under the account lock, match a report with no PlaySessionId to one
/// live Direct Play GET. A named stream is never an implicit candidate.
/// The slot ID is stable across byte ranges, unlike the transfer generation.
pub(crate) async fn implicit_id(
    db: &mut PgConnection,
    request: Request,
    edition: Uuid,
    start: bool,
) -> sqlx::Result<Option<Uuid>> {
    let rows: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT id, play_session_id FROM playback_slots
         WHERE user_id=$1 AND session_id=$2 AND item_id=$3 AND edition_id=$4 AND file_id=$5
           AND NOT downloading AND expires_at>clock_timestamp() LIMIT 2 FOR UPDATE",
    )
    .bind(request.actor)
    .bind(request.session_id)
    .bind(request.item_id)
    .bind(edition)
    .bind(request.file_id)
    .fetch_all(db)
    .await?;
    Ok(match rows.as_slice() {
        [(id, None)] if start => Some(*id),
        [(id, Some(play))] if id == play => Some(*id),
        _ => None,
    })
}

/// Never allocate a replacement slot if the original GET has expired.
pub(crate) async fn adopt(db: &mut PgConnection, id: Uuid) -> sqlx::Result<bool> {
    let change = sqlx::query(
        "UPDATE playback_slots SET play_session_id=id,
             expires_at=clock_timestamp()+interval '90 seconds'
         WHERE id=$1 AND NOT downloading AND play_session_id IS NULL AND expires_at>clock_timestamp()",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(change.rows_affected() == 1)
}

/// Caller holds the account, source and (if provided) playback ID locks.
async fn claim(
    db: &mut PgConnection,
    request: Request,
    edition: Uuid,
    admission: Admission,
) -> sqlx::Result<Option<Lease>> {
    prune(db, request.actor).await?;
    let may_start = !matches!(admission, Admission::ExistingGet);
    let downloading = matches!(admission, Admission::Download);
    // Prefer the exact ID even if terminal or bound to a different file.
    // Only an anonymous, unambiguous GET can be adopted by a new start.
    let existing: Vec<Existing> = sqlx::query_as(
        "SELECT id, play_session_id, (session_id=$3 AND edition_id=$4 AND file_id=$5
             AND expires_at IS NOT NULL) AS matches
         FROM playback_slots WHERE user_id=$1 AND downloading=$6 AND (
           play_session_id=$2 OR ((play_session_id IS NULL OR $2 IS NULL)
              AND session_id=$3 AND edition_id=$4 AND file_id=$5 AND expires_at IS NOT NULL))
         ORDER BY (play_session_id IS NOT DISTINCT FROM $2) DESC LIMIT 2",
    )
    .bind(request.actor)
    .bind(request.play_session_id)
    .bind(request.session_id)
    .bind(edition)
    .bind(request.file_id)
    .bind(downloading)
    .fetch_all(&mut *db)
    .await?;
    let result: Option<(Uuid, Uuid)> = if let Some(slot) = existing.first() {
        if !slot.matches
            || (request.play_session_id.is_none() && existing.len() > 1)
            || (!may_start && slot.play_session_id != request.play_session_id)
        {
            return Ok(None);
        }
        // Only a new GET replaces the failure handle. A start report can
        // arrive while the first response is still reading the file.
        sqlx::query_as(
            "UPDATE playback_slots SET play_session_id=coalesce(play_session_id,$2),
               generation=CASE WHEN $3 THEN gen_random_uuid() ELSE generation END,
               expires_at=clock_timestamp()+interval '90 seconds'
             WHERE id=$1 AND expires_at>clock_timestamp() RETURNING id,generation",
        )
        .bind(slot.id)
        .bind(request.play_session_id)
        .bind(!matches!(admission, Admission::StartReport))
        .fetch_optional(db)
        .await?
    } else if may_start {
        sqlx::query_as(
            "INSERT INTO playback_slots(user_id,session_id,item_id,edition_id,file_id,play_session_id,downloading)
             SELECT id,$2,$3,$4,$5,$6,$7 FROM users WHERE id=$1 AND enabled AND
               (max_streams IS NULL OR max_streams >
                 (SELECT count(*) FROM playback_slots WHERE user_id=$1 AND expires_at IS NOT NULL))
             RETURNING id,generation",
        )
        .bind(request.actor)
        .bind(request.session_id)
        .bind(request.item_id)
        .bind(edition)
        .bind(request.file_id)
        .bind(request.play_session_id)
        .bind(downloading)
        .fetch_optional(db)
        .await?
    } else {
        None
    };
    Ok(result.map(|(id, generation)| Lease {
        actor: request.actor,
        id,
        generation,
    }))
}

/// Admit a GET without recording a play or changing its confirmed position.
pub async fn admit(pool: &PgPool, request: Request) -> sqlx::Result<Option<Lease>> {
    let mut tx = pool.begin().await?;
    let lease = admit_in(&mut tx, request).await?;
    if lease.is_some() {
        tx.commit().await?;
    }
    Ok(lease)
}

/// A download is a separate transfer, even on the same device and file.
/// Hold the permission row until the current library and file are checked.
pub async fn admit_download(pool: &PgPool, request: Request) -> sqlx::Result<Option<Lease>> {
    if request.play_session_id.is_some() {
        return Ok(None);
    }
    let mut tx = pool.begin().await?;
    lock(&mut tx, request.actor).await?;
    let permitted = sqlx::query(
        "SELECT FROM users WHERE id=$1 AND enabled AND enable_content_downloading FOR SHARE",
    )
    .bind(request.actor)
    .fetch_optional(&mut *tx)
    .await?;
    if permitted.is_none() {
        return Ok(None);
    }
    let Some(cut) = authorize(&mut tx, request, false).await? else {
        return Ok(None);
    };
    let lease = claim(&mut tx, request, cut.id, Admission::Download).await?;
    if lease.is_some() {
        tx.commit().await?;
    }
    Ok(lease)
}

/// Keep the admission tentative until the server rechecks the current
/// presentation. Roll back when a concurrent seek has superseded this GET.
pub async fn admit_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request: Request,
) -> sqlx::Result<Option<Lease>> {
    let Some(cut) = authorize(tx, request, request.play_session_id.is_some()).await? else {
        return Ok(None);
    };
    let admission = if let Some(id) = request.play_session_id {
        let Some((state, _)) = crate::progress::binding(tx, request, id, cut.id, true).await?
        else {
            return Ok(None);
        };
        match state.as_str() {
            "reserved" => Admission::Get,
            "active" | "superseded" => Admission::ExistingGet,
            _ => return Ok(None),
        }
    } else {
        Admission::Get
    };
    claim(tx, request, cut.id, admission).await
}

/// A stop with no position writer can acknowledge an already closed lease.
/// A reservation alone, or a request for the wrong file, never qualifies.
pub(crate) async fn close(db: &mut PgConnection, play: Playback) -> sqlx::Result<bool> {
    let updated = sqlx::query(
        "UPDATE playback_slots SET expires_at=NULL WHERE play_session_id=$1 AND file_id=$2",
    )
    .bind(play.play_session_id)
    .bind(play.file_id)
    .execute(db)
    .await?;
    Ok(updated.rows_affected() == 1)
}

/// Update only a verified report. Expired and closed slots are never revived.
pub(crate) async fn activity(
    db: &mut PgConnection,
    play_session_id: Uuid,
    file: Uuid,
    stop: bool,
) -> sqlx::Result<bool> {
    let updated = sqlx::query(
        "UPDATE playback_slots SET expires_at=CASE WHEN $3 THEN NULL
             ELSE clock_timestamp()+interval '90 seconds' END
         WHERE play_session_id=$1 AND file_id=$2 AND expires_at>clock_timestamp()",
    )
    .bind(play_session_id)
    .bind(file)
    .bind(stop)
    .execute(db)
    .await?;
    Ok(updated.rows_affected() == 1)
}

/// Keep all overlapping ranges alive under the same slot. A newer GET
/// invalidates an older failure callback but does not interrupt its reads.
pub async fn renew(pool: &PgPool, lease: &Lease) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    lock(&mut tx, lease.actor).await?;
    prune(&mut tx, lease.actor).await?;
    let saved = sqlx::query(
        "UPDATE playback_slots SET expires_at=clock_timestamp()+interval '90 seconds'
         WHERE id=$1 AND user_id=$2 AND expires_at>clock_timestamp()",
    )
    .bind(lease.id)
    .bind(lease.actor)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(saved.rows_affected() == 1)
}

/// Release only the request generation that actually failed.
pub async fn fail(pool: &PgPool, lease: &Lease) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    lock(&mut tx, lease.actor).await?;
    sqlx::query(
        "WITH closed AS (
           UPDATE playback_slots SET expires_at=NULL
           WHERE user_id=$1 AND id=$2 AND generation=$3 AND play_session_id IS NOT NULL
         )
         DELETE FROM playback_slots WHERE user_id=$1 AND id=$2 AND generation=$3 AND play_session_id IS NULL",
    )
    .bind(lease.actor)
    .bind(lease.id)
    .bind(lease.generation)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}
