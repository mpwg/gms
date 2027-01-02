// SPDX-License-Identifier: AGPL-3.0-or-later

//! API logins, reported capabilities and current playback.

use crate::progress::PlayerState;
use crate::sessions::{Session, SessionError};
use sqlx::{
    FromRow, PgPool, Postgres, Row, Transaction,
    types::{Json, JsonValue},
};
use uuid::Uuid;

/// The most recent active report with a live lease on its exact source.
#[derive(Debug, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Playing {
    pub item_id: Uuid,
    pub file_id: Uuid,
    pub name: String,
    pub kind: String,
    pub position_ticks: Option<i64>,
    pub state: Json<PlayerState>,
}

#[derive(Debug, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Viewing {
    pub item_id: Uuid,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Member {
    pub user_id: Uuid,
    pub username: String,
}

#[derive(Debug, FromRow)]
pub struct Active {
    pub id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub server_id: Uuid,
    pub app_name: String,
    pub app_version: String,
    pub external_id: String,
    pub device_name: String,
    pub custom_name: Option<String>,
    pub last_activity: String,
    pub last_playback: Option<String>,
    pub playing: Option<Playing>,
    pub viewing: Option<Viewing>,
    pub members: Vec<Member>,
    pub capabilities: Option<JsonValue>,
}

/// Read the caller's current permissions and visible logins in one snapshot.
/// A positive activity window is measured in seconds.
pub async fn list(
    pool: &PgPool,
    actor: &Session,
    device: Option<&str>,
    active_within: i32,
) -> Result<Vec<Active>, SessionError> {
    if device.is_some_and(|id| id.contains('\0')) {
        return Err(SessionError::InvalidDevice);
    }
    let rows = sqlx::query(
        r#"WITH live AS (
               SELECT s.id, s.user_id, u.username, s.app_name, s.app_version,
                      d.external_id, d.name AS device_name, o.custom_name,
                      c.payload AS capabilities, p.last_seen_at,
                      v.item_id AS viewing_id,
                      greatest(s.created_at, c.reported_at, p.last_seen_at, v.reported_at) AS activity
               FROM sessions s
               JOIN users u ON u.id=s.user_id
               JOIN devices d ON d.id=s.device_id
               LEFT JOIN device_options o USING (external_id)
               LEFT JOIN session_capabilities c ON c.session_id=s.id
               LEFT JOIN session_viewing v ON v.session_id=s.id
               LEFT JOIN LATERAL (
                   SELECT last_seen_at FROM playback_sessions WHERE session_id=s.id
                   ORDER BY last_seen_at DESC LIMIT 1
               ) p ON true
               WHERE u.enabled AND NOT s.admin_browser AND s.revoked_at IS NULL
                 AND s.expires_at>statement_timestamp()
                 AND ($4::text IS NULL OR lower(d.external_id)=lower($4))
           )
           SELECT live.*, server.id AS server_id,
                  (SELECT ROW(i.id,coalesce(title.value,i.name),i.kind)
                   FROM gms_available_items(live.user_id) i
                   LEFT JOIN LATERAL gms_text_fields(actor.id,i.id) title ON title.field='title'
                   WHERE i.id=live.viewing_id) AS viewing,
                  ARRAY(SELECT ROW(u.id,u.username)
                        FROM session_members m JOIN users u ON u.id=m.user_id
                        WHERE m.session_id=live.id AND u.enabled
                        ORDER BY lower(u.username),u.id) AS members,
                  (SELECT ROW(p.item_id, p.file_id, coalesce(title.value,i.name), i.kind,
                              p.position_ticks, p.reported_state)
                   FROM playback_sessions p
                   JOIN playback_slots slot USING (user_id, session_id, item_id, edition_id, file_id)
                   JOIN gms_active_files a ON a.edition_id=p.edition_id AND a.file_id=p.file_id
                   JOIN gms_readable_libraries(p.user_id) l ON l.id=a.library_id
                   JOIN media_files f ON f.id=p.file_id
                   JOIN items i ON i.id=p.item_id
                   LEFT JOIN LATERAL gms_text_fields(actor.id,p.item_id) title ON title.field='title'
                   WHERE p.session_id=live.id AND p.user_id=live.user_id AND p.state='active'
                     AND slot.play_session_id=p.id AND NOT slot.downloading
                     AND slot.expires_at>statement_timestamp() AND f.available AND NOT f.needs_review
                   ORDER BY p.last_seen_at DESC, p.id LIMIT 1) AS playing,
                  to_char(activity AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS last_activity,
                  to_char(last_seen_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS last_playback
           FROM sessions login JOIN users actor ON actor.id=login.user_id
           CROSS JOIN server_identity server
           LEFT JOIN live ON (actor.role='admin' OR live.user_id=actor.id)
               AND ($5::int<=0 OR activity>=statement_timestamp()-$5*interval '1 second')
           WHERE login.id=$1 AND actor.id=$2 AND login.device_id=$3 AND actor.enabled
             AND NOT login.admin_browser AND login.revoked_at IS NULL
             AND login.expires_at>statement_timestamp()
           ORDER BY activity DESC, live.id"#,
    )
    .bind(actor.id)
    .bind(actor.user_id)
    .bind(actor.device_id)
    .bind(device)
    .bind(active_within)
    .fetch_all(pool)
    .await?;

    // A valid caller with no matches still has a row, with a null login ID.
    if rows.is_empty() {
        return Err(SessionError::Unauthorized);
    }
    let mut visible = Vec::with_capacity(rows.len());
    for row in rows {
        if row.try_get::<Option<Uuid>, _>("id")?.is_some() {
            visible.push(Active::from_row(&row)?);
        }
    }
    Ok(visible)
}

// Lock in device revocation order. Aggregating the two expiry times forces
// PostgreSQL to acquire both locks before checking either login's lifetime.
async fn report_transaction(
    pool: &PgPool,
    actor: &Session,
    target: Uuid,
) -> Result<Option<Transaction<'static, Postgres>>, SessionError> {
    let mut tx = pool.begin().await?;
    let active: bool = sqlx::query_scalar(
        "WITH locked AS (
             SELECT s.id, s.device_id, s.expires_at
             FROM users u JOIN sessions s ON s.user_id=u.id
             WHERE u.id=$2 AND u.enabled AND s.id IN ($1,$4)
               AND NOT s.admin_browser AND s.revoked_at IS NULL
             ORDER BY s.id FOR SHARE OF u,s
         )
         SELECT (max(expires_at) FILTER (WHERE id=$4)>clock_timestamp()) IS TRUE
         FROM locked
         HAVING max(expires_at) FILTER (WHERE id=$1 AND device_id=$3)>clock_timestamp()",
    )
    .bind(actor.id)
    .bind(actor.user_id)
    .bind(actor.device_id)
    .bind(target)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(SessionError::Unauthorized)?;
    Ok(active.then_some(tx))
}

/// Record what a client is looking at, independently of any playing item.
/// As with capability reports, only the same account can name another login.
pub async fn view(
    pool: &PgPool,
    actor: &Session,
    target: Uuid,
    item: Uuid,
) -> Result<bool, SessionError> {
    let Some(mut tx) = report_transaction(pool, actor, target).await? else {
        return Ok(false);
    };
    let written = sqlx::query(
        "INSERT INTO session_viewing(session_id,item_id)
         SELECT $1,id FROM gms_available_items($2) WHERE id=$3
         ON CONFLICT (session_id) DO UPDATE
         SET item_id=excluded.item_id, reported_at=clock_timestamp()",
    )
    .bind(target)
    .bind(actor.user_id)
    .bind(item)
    .execute(&mut *tx)
    .await?;
    if written.rows_affected() == 0 {
        return Err(SessionError::InvalidDevice);
    }
    tx.commit().await?;
    Ok(true)
}

/// Replace the current API login's capabilities.
pub async fn report(
    pool: &PgPool,
    actor: &Session,
    payload: &JsonValue,
) -> Result<(), SessionError> {
    if !report_to(pool, actor, actor.id, payload).await? {
        return Err(SessionError::Unauthorized);
    }
    Ok(())
}

/// Replace the capabilities of another login on the same account. Return
/// false if the target is missing, inactive or belongs to a different account.
pub async fn report_to(
    pool: &PgPool,
    actor: &Session,
    target: Uuid,
    payload: &JsonValue,
) -> Result<bool, SessionError> {
    let Some(mut tx) = report_transaction(pool, actor, target).await? else {
        return Ok(false);
    };
    sqlx::query(
        "INSERT INTO session_capabilities(session_id, payload) VALUES ($1,$2)
         ON CONFLICT (session_id) DO UPDATE
         SET payload=excluded.payload, reported_at=clock_timestamp()",
    )
    .bind(target)
    .bind(payload)
    .execute(&mut *tx)
    .await
    .map_err(|error| match error.as_database_error() {
        // JSONB rejects NUL even when escaped in a JSON string or key.
        Some(db) if db.is_check_violation() || db.code().as_deref() == Some("22P05") => {
            SessionError::InvalidDevice
        }
        _ => SessionError::Unavailable,
    })?;
    tx.commit().await?;
    Ok(true)
}
