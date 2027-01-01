// SPDX-License-Identifier: AGPL-3.0-or-later

//! Localized catalog texts and field-specific manual corrections.

use std::collections::BTreeMap;

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::accounts::{AccountError, admin_transaction};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Provider {
    Tmdb,
    Tvdb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Field {
    Title,
    Overview,
    OriginalTitle,
    Tagline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Translation<'a> {
    pub language: &'a str,
    pub field: Field,
    pub value: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Resolved {
    pub language: String,
    pub field: Field,
    pub value: String,
    pub source: String,
    pub locked: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("metadata access denied")]
    Forbidden,
    #[error("invalid metadata input")]
    Invalid,
    #[error("metadata storage unavailable")]
    Database,
}

impl From<AccountError> for Error {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::Forbidden => Self::Forbidden,
            _ => Self::Database,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        if error
            .as_database_error()
            .is_some_and(|db| db.is_foreign_key_violation() || db.is_check_violation())
        {
            Self::Invalid
        } else {
            Self::Database
        }
    }
}

// Restrict tags to language, optional script, and optional alphabetic or
// numeric region. Extensions and private-use subtags are outside this API.
fn normalize(language: &str) -> Result<String, Error> {
    if language.len() > 16 {
        return Err(Error::Invalid);
    }
    let letters = |s: &str| s.bytes().all(|b| b.is_ascii_alphabetic());
    let mut parts = language.split('-');
    let base = parts.next().ok_or(Error::Invalid)?;
    if !matches!(base.len(), 2 | 3) || !letters(base) {
        return Err(Error::Invalid);
    }
    let mut region = parts.next();
    if region.is_some_and(|s| s.len() == 4 && letters(s)) {
        region = parts.next();
    }
    if let Some(tag) = region {
        let valid = match tag.len() {
            2 => letters(tag),
            3 => tag.bytes().all(|b| b.is_ascii_digit()),
            _ => false,
        };
        if !valid || parts.next().is_some() {
            return Err(Error::Invalid);
        }
    }
    Ok(language.to_ascii_lowercase())
}

/// Set the library's language order and enabled providers in priority order.
/// A language can appear only once, including the default.
pub async fn configure(
    pool: &PgPool,
    actor: Uuid,
    library: Uuid,
    default_language: &str,
    fallbacks: &[&str],
    providers: &[Provider],
) -> Result<(), Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    if fallbacks.len() > 16
        || providers.is_empty()
        || providers
            .iter()
            .enumerate()
            .any(|(i, p)| providers[..i].contains(p))
    {
        return Err(Error::Invalid);
    }
    let default_language = normalize(default_language)?;
    let mut languages = Vec::with_capacity(fallbacks.len());
    for fallback in fallbacks {
        let tag = normalize(fallback)?;
        if tag == default_language || languages.contains(&tag) {
            return Err(Error::Invalid);
        }
        languages.push(tag);
    }
    sqlx::query(
        "INSERT INTO metadata_policies(library_id,default_language,fallbacks,providers)
         VALUES($1,$2,$3,$4)
         ON CONFLICT(library_id) DO UPDATE SET default_language=excluded.default_language,
             fallbacks=excluded.fallbacks,providers=excluded.providers",
    )
    .bind(library)
    .bind(default_language)
    .bind(languages)
    .bind(providers)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Change only the authenticated account's preference. Clearing it restores
/// the library default without affecting other viewers.
pub async fn set_language(pool: &PgPool, actor: Uuid, language: Option<&str>) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    if sqlx::query("SELECT id FROM users WHERE id=$1 AND enabled FOR UPDATE")
        .bind(actor)
        .fetch_optional(&mut *tx)
        .await?
        .is_none()
    {
        return Err(Error::Forbidden);
    }
    match language {
        Some(tag) => sqlx::query(
            "INSERT INTO metadata_preferences(user_id,language) VALUES($1,$2)
             ON CONFLICT(user_id) DO UPDATE SET language=excluded.language",
        )
        .bind(actor)
        .bind(normalize(tag)?),
        None => sqlx::query("DELETE FROM metadata_preferences WHERE user_id=$1").bind(actor),
    }
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn edit(pool: &PgPool, actor: Uuid, item: Uuid) -> Result<Transaction<'_, Postgres>, Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    if sqlx::query("SELECT id FROM items WHERE id=$1 FOR KEY SHARE")
        .bind(item)
        .fetch_optional(&mut *tx)
        .await?
        .is_none()
    {
        return Err(Error::Invalid);
    }
    Ok(tx)
}

/// Upsert a provider's partial response atomically. An omitted field retains
/// its previous value, including any value hidden by a manual correction.
pub async fn ingest(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    provider: Provider,
    entries: &[Translation<'_>],
) -> Result<(), Error> {
    save(pool, actor, item, Some(provider), entries).await
}

/// Lock a single field in one language until an administrator releases it.
pub async fn correct(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    entry: Translation<'_>,
) -> Result<(), Error> {
    save(pool, actor, item, None, &[entry]).await
}

async fn save(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    provider: Option<Provider>,
    entries: &[Translation<'_>],
) -> Result<(), Error> {
    let mut tx = edit(pool, actor, item).await?;
    // Validate the entire batch and lock keys in the same order across imports.
    let mut rows = BTreeMap::new();
    for entry in entries {
        let key = (normalize(entry.language)?, entry.field);
        if entry.value.len() > 65_536
            || entry.value.trim().is_empty()
            || entry.value.contains('\0')
            || rows.insert(key, entry.value).is_some()
        {
            return Err(Error::Invalid);
        }
    }
    let (languages, fields, values): (Vec<_>, Vec<_>, Vec<_>) = rows
        .into_iter()
        .map(|((language, field), value)| (language, field, value))
        .collect();
    sqlx::query(
        "INSERT INTO metadata_values AS v(item_id,language,field,source,value)
         SELECT $1,language,field,coalesce($2::text,'manual'),value
         FROM unnest($3::text[],$4::text[],$5::text[]) AS t(language,field,value)
         ON CONFLICT(item_id,language,field,source) DO UPDATE
             SET value=excluded.value,updated_at=clock_timestamp()
             WHERE v.value IS DISTINCT FROM excluded.value",
    )
    .bind(item)
    .bind(provider)
    .bind(languages)
    .bind(fields)
    .bind(values)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Release a single correction. All imported translations remain available.
pub async fn unlock(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    language: &str,
    field: Field,
) -> Result<(), Error> {
    let mut tx = edit(pool, actor, item).await?;
    sqlx::query(
        "DELETE FROM metadata_values
         WHERE item_id=$1 AND language=$2 AND field=$3 AND source='manual'",
    )
    .bind(item)
    .bind(normalize(language)?)
    .bind(field)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Read the visible selection once per field. Missing and inaccessible items
/// both yield an empty result.
pub async fn fields(pool: &PgPool, actor: Uuid, item: Uuid) -> Result<Vec<Resolved>, Error> {
    Ok(sqlx::query_as(
        r#"SELECT field,value,language,source,locked,
               to_char(updated_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS updated_at
           FROM gms_text_fields($1,$2) ORDER BY field"#,
    )
    .bind(actor)
    .bind(item)
    .fetch_all(pool)
    .await?)
}
