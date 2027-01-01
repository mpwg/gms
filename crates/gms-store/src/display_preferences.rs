// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-client display preferences for the authenticated account.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::{PgPool, types::Json};
use uuid::Uuid;

pub type Custom = BTreeMap<String, Option<String>>;

/// One version of a view, always read and replaced in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preferences {
    pub sort_by: String,
    pub descending: bool,
    pub remember_indexing: bool,
    pub remember_sorting: bool,
    pub vertical: bool,
    pub show_sidebar: bool,
    pub show_backdrop: bool,
    pub custom: Custom,
}

fn validate_client(client: &str) -> sqlx::Result<()> {
    if client.trim().is_empty()
        || client.chars().count() > 256
        || client.chars().any(char::is_control)
    {
        return Err(sqlx::Error::InvalidArgument(
            "Invalid display preferences client".into(),
        ));
    }
    Ok(())
}

pub async fn load(
    pool: &PgPool,
    actor: Uuid,
    client: &str,
    id: Uuid,
) -> sqlx::Result<Option<Preferences>> {
    validate_client(client)?;
    sqlx::query_scalar::<_, Json<Preferences>>(
        "SELECT p.settings
         FROM display_preferences p JOIN users u ON u.id=p.user_id
         WHERE u.id=$1 AND u.enabled AND p.client=$2 AND p.id=$3",
    )
    .bind(actor)
    .bind(client)
    .bind(id)
    .fetch_optional(pool)
    .await
    .map(|row| row.map(|Json(settings)| settings))
}

/// Replace one record. The shared user lock keeps the account enabled through
/// the upsert. Missing and disabled accounts write no row and return false.
pub async fn save(
    pool: &PgPool,
    actor: Uuid,
    client: &str,
    id: Uuid,
    prefs: &Preferences,
) -> sqlx::Result<bool> {
    validate_client(client)?;
    let result = sqlx::query(
        "INSERT INTO display_preferences (user_id, client, id, settings)
         SELECT id, $2, $3, $4
         FROM users WHERE id=$1 AND enabled FOR SHARE
         ON CONFLICT (user_id, client, id) DO UPDATE SET settings=excluded.settings",
    )
    .bind(actor)
    .bind(client)
    .bind(id)
    .bind(Json(prefs))
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}
