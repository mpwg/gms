// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only catalog data for the library administration forms.

use crate::{accounts::AccountError, browse, catalog::ItemKind, metadata};
use sqlx::PgPool;
use uuid::Uuid;

pub const PAGE_SIZE: i64 = 50;

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Title {
    pub id: Uuid,
    pub name: String,
    pub kind: ItemKind,
}

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Image {
    pub tag: Uuid,
    pub source: String,
    pub locked: bool,
}

#[derive(Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "record")]
pub struct Detail {
    pub title: Title,
    pub language: String,
    pub fields: Vec<metadata::Resolved>,
    pub primary: Option<Image>,
    pub backdrop: Option<Image>,
}

/// Page available items by catalog name, independent of anyone's language.
/// An existing empty library has a total of zero, even past the last page.
pub async fn title_page(
    pool: &PgPool,
    actor: Uuid,
    library: Uuid,
    offset: i64,
) -> Result<browse::Page<Title>, AccountError> {
    if offset < 0 {
        return Err(AccountError::Invalid);
    }
    let (found, total, items) = sqlx::query_as::<_, (bool, i64, Vec<Title>)>(
        "WITH visible AS (
             SELECT id, name, kind FROM gms_available_items($1) WHERE library_id=$2
         )
         SELECT EXISTS(SELECT FROM libraries WHERE id=$2),
                (SELECT count(*) FROM visible),
                ARRAY(SELECT ROW(id, name, kind) FROM visible
                      ORDER BY name, id LIMIT $3 OFFSET $4)
         WHERE EXISTS(SELECT FROM users WHERE id=$1 AND enabled AND role='admin')",
    )
    .bind(actor)
    .bind(library)
    .bind(PAGE_SIZE)
    .bind(offset)
    .fetch_optional(pool)
    .await?
    .ok_or(AccountError::Forbidden)?;
    if !found {
        return Err(AccountError::NotFound);
    }
    Ok(browse::Page { items, total })
}

/// Resolve only the requested language for editing. A fallback from another
/// language would let the form display or release the wrong correction.
pub async fn detail(
    pool: &PgPool,
    actor: Uuid,
    library: Uuid,
    item: Uuid,
    language: &str,
) -> Result<Detail, AccountError> {
    let language = metadata::normalize(language).map_err(|_| AccountError::Invalid)?;
    sqlx::query_scalar::<_, Option<Detail>>(
        r#"SELECT (
               WITH art AS (
                   SELECT kind, ROW(tag, source, source='manual') AS image
                   FROM gms_selected_artwork WHERE item_id=$3
               )
               SELECT ROW(
                   ROW(i.id, i.name, i.kind), $4::text,
                   ARRAY(
                       SELECT DISTINCT ON (v.field) ROW(
                           v.language, v.field, v.value, v.source, v.source='manual',
                           to_char(v.updated_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
                       )
                       FROM metadata_values v
                       JOIN unnest(array_prepend('manual', coalesce(p.providers, ARRAY['tmdb','tvdb'])))
                           WITH ORDINALITY AS priority(source, rank) ON priority.source=v.source
                       WHERE v.item_id=i.id AND v.language=$4
                       ORDER BY v.field, priority.rank
                   ),
                   (SELECT image FROM art WHERE kind='primary'),
                   (SELECT image FROM art WHERE kind='backdrop')
               )
               FROM gms_available_items($1) i
               LEFT JOIN metadata_policies p ON p.library_id=i.library_id
               WHERE i.library_id=$2 AND i.id=$3
           )
           WHERE EXISTS(SELECT FROM users WHERE id=$1 AND enabled AND role='admin')"#,
    )
    .bind(actor)
    .bind(library)
    .bind(item)
    .bind(language)
    .fetch_optional(pool)
    .await?
    .ok_or(AccountError::Forbidden)?
    .ok_or(AccountError::NotFound)
}
