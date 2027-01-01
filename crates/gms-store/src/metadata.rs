// SPDX-License-Identifier: AGPL-3.0-or-later

//! Localized catalog texts and field-specific manual corrections.

use std::collections::{BTreeMap, BTreeSet};

use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    accounts::{AccountError, Role, admin_transaction},
    catalog::ItemKind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Provider {
    Tmdb,
    Tvdb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub id: i32,
    pub kind: ItemKind,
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

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow, sqlx::Type)]
#[sqlx(type_name = "record")]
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
pub(crate) fn normalize(language: &str) -> Result<String, Error> {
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
    write_language(tx, actor, language).await
}

/// Let an enabled administrator set or clear any existing account's preference,
/// including a disabled account's.
pub async fn set_user_language(
    pool: &PgPool,
    actor: Uuid,
    user: Uuid,
    language: Option<&str>,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    // Two administrators can edit each other. Lock both accounts in ID order.
    let accounts: Vec<(Uuid, Role, bool)> = sqlx::query_as(
        "SELECT id,role,enabled FROM users WHERE id IN ($1,$2)
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(actor)
    .bind(user)
    .fetch_all(&mut *tx)
    .await?;
    if !accounts.contains(&(actor, Role::Admin, true)) {
        return Err(Error::Forbidden);
    }
    if !accounts.iter().any(|(id, _, _)| *id == user) {
        return Err(Error::Invalid);
    }
    write_language(tx, user, language).await
}

async fn write_language(
    mut tx: Transaction<'_, Postgres>,
    user: Uuid,
    language: Option<&str>,
) -> Result<(), Error> {
    match language {
        Some(tag) => sqlx::query(
            "INSERT INTO metadata_preferences(user_id,language) VALUES($1,$2)
             ON CONFLICT(user_id) DO UPDATE SET language=excluded.language",
        )
        .bind(user)
        .bind(normalize(tag)?),
        None => sqlx::query("DELETE FROM metadata_preferences WHERE user_id=$1").bind(user),
    }
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn edit(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
) -> Result<(Transaction<'_, Postgres>, ItemKind), Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    // Serialize field changes for one item. The exclusive lock also blocks
    // new foreign-key references before we read the current provider IDs.
    let kind = sqlx::query_scalar("SELECT kind FROM items WHERE id=$1 FOR UPDATE")
        .bind(item)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Invalid)?;
    Ok((tx, kind))
}

/// Resolve one provider ID for an authorized request. End the transaction
/// before any network access. The response must be checked again at import.
pub async fn target(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    provider: Provider,
) -> Result<Target, Error> {
    let (mut tx, kind) = edit(pool, actor, item).await?;
    let id = provider_id(&mut tx, item, provider).await?;
    tx.commit().await?;
    Ok(Target { id, kind })
}

enum Source {
    Manual,
    Partial(Provider),
    Identified(Provider, i32),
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
    save(pool, actor, item, Source::Partial(provider), entries).await
}

/// Bind a translation response to its current provider ID before publishing.
/// A manager's own record number is never a metadata provider ID.
/// Pass the complete TMDB translations list or a partial TVDB response.
pub async fn ingest_identified(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    provider: Provider,
    expected_id: i32,
    values: &[Translation<'_>],
) -> Result<(), Error> {
    save(
        pool,
        actor,
        item,
        Source::Identified(provider, expected_id),
        values,
    )
    .await
}

pub(crate) async fn verify_id(
    db: &mut PgConnection,
    item: Uuid,
    provider: Provider,
    expected: i32,
) -> Result<(), Error> {
    if expected != provider_id(db, item, provider).await? {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(crate) async fn provider_id(
    db: &mut PgConnection,
    item: Uuid,
    provider: Provider,
) -> Result<i32, Error> {
    let managed_kind = match provider {
        Provider::Tmdb => ItemKind::Movie,
        Provider::Tvdb => ItemKind::Series,
    };
    // Lock existing evidence through commit, including records that could
    // gain a provider ID. Repeated evidence for the same ID counts once.
    let ids: Vec<String> = sqlx::query_scalar(
        r#"WITH direct AS (
               SELECT source,external_id FROM external_ids WHERE item_id=$1 FOR SHARE
           ), managed AS (
               SELECT kind,provider FROM managed_titles WHERE item_id=$1 FOR SHARE
           )
           SELECT external_id FROM direct WHERE lower(source COLLATE "C")=$2
           UNION
           SELECT provider::text FROM managed WHERE kind=$3 AND provider IS NOT NULL
           LIMIT 2"#,
    )
    .bind(item)
    .bind(provider)
    .bind(managed_kind)
    .fetch_all(db)
    .await?;
    let [id] = ids.as_slice() else {
        return Err(Error::Invalid);
    };
    let number = id.parse::<i32>().map_err(|_| Error::Invalid)?;
    if number <= 0 || number.to_string() != *id {
        return Err(Error::Invalid);
    }
    Ok(number)
}

async fn retire_ambiguous_fallbacks(
    db: &mut PgConnection,
    item: Uuid,
    rows: &BTreeMap<(String, Field), &str>,
) -> Result<(), Error> {
    // TMDB supplies language-region pairs. Its importer also supplies a
    // language-wide text when all regional values for that field agree.
    // Missing information alone never invalidates an earlier translation.
    let mut first = BTreeMap::new();
    let mut stale = BTreeSet::new();
    for ((language, field), &value) in rows {
        let Some((base, region)) = language.split_once('-') else {
            continue;
        };
        if base.len() != 2 || region.len() != 2 {
            continue;
        }
        let key = (base, *field);
        if *first.entry(key).or_insert(value) != value
            && !rows.contains_key(&(base.to_owned(), *field))
        {
            stale.insert(key);
        }
    }
    if !stale.is_empty() {
        let (languages, fields): (Vec<_>, Vec<_>) = stale.into_iter().unzip();
        sqlx::query(
            "DELETE FROM metadata_values v
             USING unnest($2::text[],$3::text[]) AS t(language,field)
             WHERE v.item_id=$1 AND v.source='tmdb'
               AND v.language=t.language AND v.field=t.field",
        )
        .bind(item)
        .bind(languages)
        .bind(fields)
        .execute(db)
        .await?;
    }
    Ok(())
}

/// Lock a single field in one language until an administrator releases it.
pub async fn correct(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    entry: Translation<'_>,
) -> Result<(), Error> {
    save(pool, actor, item, Source::Manual, &[entry]).await
}

async fn save(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    source: Source,
    entries: &[Translation<'_>],
) -> Result<(), Error> {
    let (mut tx, _) = edit(pool, actor, item).await?;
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
    let provider = match source {
        Source::Manual => None,
        Source::Partial(provider) => Some(provider),
        Source::Identified(provider, expected) => {
            verify_id(&mut tx, item, provider, expected).await?;
            if provider == Provider::Tmdb {
                retire_ambiguous_fallbacks(&mut tx, item, &rows).await?;
            }
            Some(provider)
        }
    };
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
    let (mut tx, _) = edit(pool, actor, item).await?;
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
