// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only library configuration for administration forms.

use crate::{accounts::AccountError, artwork, metadata, overview::Library};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Root {
    pub id: Uuid,
    pub path: String,
    pub scan_generation: i64,
}

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Settings {
    pub library: Library,
    pub roots: Vec<Root>,
    pub default_language: String,
    pub fallbacks: Vec<String>,
    pub text_providers: Vec<metadata::Provider>,
    pub artwork_providers: Vec<artwork::Provider>,
}

/// Read committed roots and policies from the same snapshot as the admin check.
/// Defaults mirror gms_text_fields and gms_selected_artwork, without applying
/// the administrator's personal language preference.
pub async fn load(pool: &PgPool, actor: Uuid, library: Uuid) -> Result<Settings, AccountError> {
    // The outer query returns no row for an unauthorized caller. Only an
    // administrator can observe a missing library as a NULL inner result.
    sqlx::query_scalar::<_, Option<Settings>>(
        "SELECT (
             SELECT ROW(
                 ROW(l.id, l.name, l.kind),
                 ARRAY(SELECT ROW(r.id, r.path, r.scan_generation)
                       FROM media_roots r WHERE r.library_id=l.id ORDER BY r.path, r.id),
                 coalesce(m.default_language, lower(s.metadata_language)),
                 coalesce(m.fallbacks, '{}'::text[]),
                 coalesce(m.providers, ARRAY['tmdb','tvdb']),
                 coalesce(a.providers, ARRAY['tmdb','tvdb','fanart'])
             )
             FROM libraries l
             CROSS JOIN server_identity s
             LEFT JOIN metadata_policies m ON m.library_id=l.id
             LEFT JOIN artwork_policies a ON a.library_id=l.id
             WHERE l.id=$2
         )
         WHERE EXISTS (SELECT FROM users WHERE id=$1 AND enabled AND role='admin')",
    )
    .bind(actor)
    .bind(library)
    .fetch_optional(pool)
    .await?
    .ok_or(AccountError::Forbidden)?
    .ok_or(AccountError::NotFound)
}
