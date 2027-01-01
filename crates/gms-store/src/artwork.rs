// SPDX-License-Identifier: AGPL-3.0-or-later

//! Provider artwork and per-item manual selections.

use sqlx::{PgConnection, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{
    accounts::{AccountError, admin_transaction},
    catalog::ItemKind,
    metadata,
    posters::{self, Format, SaveError},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Kind {
    Primary,
    Backdrop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Provider {
    Tmdb,
    Tvdb,
    Fanart,
}

#[derive(Clone, Copy)]
pub struct Import<'a> {
    pub kind: Kind,
    pub asset: &'a str,
    pub bytes: &'a [u8],
}

#[derive(Debug, sqlx::FromRow)]
pub struct Image {
    pub tag: Uuid,
    pub format: Format,
    pub length: i32,
    pub data: Option<Vec<u8>>,
    pub source: String,
    pub asset: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    pub tag: Uuid,
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    pub size: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("artwork access denied")]
    Forbidden,
    #[error("invalid artwork input")]
    Invalid,
    #[error("artwork storage unavailable")]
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

impl From<metadata::Error> for Error {
    fn from(error: metadata::Error) -> Self {
        match error {
            metadata::Error::Forbidden => Self::Forbidden,
            metadata::Error::Invalid => Self::Invalid,
            metadata::Error::Database => Self::Database,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        match error.as_database_error() {
            Some(db) if db.is_foreign_key_violation() || db.is_check_violation() => Self::Invalid,
            _ => Self::Database,
        }
    }
}

/// Prioritize the library's enabled image providers independently of its text policy.
pub async fn configure(
    pool: &PgPool,
    actor: Uuid,
    library: Uuid,
    providers: &[Provider],
) -> Result<(), Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    if providers.is_empty()
        || providers
            .iter()
            .enumerate()
            .any(|(i, p)| providers[..i].contains(p))
    {
        return Err(Error::Invalid);
    }
    sqlx::query(
        "INSERT INTO artwork_policies(library_id, providers) VALUES ($1, $2)
         ON CONFLICT(library_id) DO UPDATE SET providers=excluded.providers",
    )
    .bind(library)
    .bind(providers)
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

// Keep opaque provider identifiers, including a leading slash on a poster
// name. Never store a full URL, query parameters or relative path segments.
fn valid_asset(id: &str) -> bool {
    (1..=512).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_graphic())
        && !id.contains([':', '?', '#', '\\', '='])
        && id
            .strip_prefix('/')
            .unwrap_or(id)
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
}

/// Refresh one provider's image, even while a manual selection is active.
pub async fn ingest(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    kind: Kind,
    provider: Provider,
    asset: &str,
    bytes: &[u8],
) -> Result<(), Error> {
    let tx = edit(pool, actor, item).await?;
    save(tx, item, kind, Some((provider, asset)), bytes).await
}

fn identity(provider: Provider, kind: ItemKind) -> Result<metadata::Provider, Error> {
    match (provider, kind) {
        (Provider::Tmdb, _) | (Provider::Fanart, ItemKind::Movie) => Ok(metadata::Provider::Tmdb),
        (Provider::Tvdb, _) | (Provider::Fanart, ItemKind::Series) => Ok(metadata::Provider::Tvdb),
        (Provider::Fanart, ItemKind::Season | ItemKind::Episode) => Err(Error::Invalid),
    }
}

/// Fanart identifies movies by TMDB and series by TVDB.
pub async fn target(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    provider: Provider,
) -> Result<metadata::Target, Error> {
    let (mut tx, kind) = metadata::edit(pool, actor, item).await?;
    let id = metadata::provider_id(&mut tx, item, identity(provider, kind)?).await?;
    tx.commit().await?;
    Ok(metadata::Target { id, kind })
}

/// Recheck the provider ID under the item lock before publishing a response.
pub async fn ingest_identified(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    provider: Provider,
    expected_id: i32,
    image: Import<'_>,
) -> Result<(), Error> {
    let (mut tx, kind) = metadata::edit(pool, actor, item).await?;
    metadata::verify_id(&mut tx, item, identity(provider, kind)?, expected_id).await?;
    save(
        tx,
        item,
        image.kind,
        Some((provider, image.asset)),
        image.bytes,
    )
    .await
}

/// Override the selected image until this kind is unlocked.
pub async fn select(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    kind: Kind,
    bytes: &[u8],
) -> Result<(), Error> {
    let tx = edit(pool, actor, item).await?;
    save(tx, item, kind, None, bytes).await
}

async fn save(
    mut tx: Transaction<'_, Postgres>,
    item: Uuid,
    kind: Kind,
    origin: Option<(Provider, &str)>,
    bytes: &[u8],
) -> Result<(), Error> {
    store(&mut tx, item, kind, origin, bytes)
        .await
        .map_err(|error| match error {
            SaveError::Invalid => Error::Invalid,
            SaveError::Database(error) => Error::from(error),
        })?;
    tx.commit().await?;
    Ok(())
}

/// Validate and store a provider, manual or local image on the caller's connection.
pub(crate) async fn store(
    db: &mut PgConnection,
    item: Uuid,
    kind: Kind,
    origin: Option<(Provider, &str)>,
    bytes: &[u8],
) -> Result<(), SaveError> {
    let (provider, asset) = origin.unzip();
    if asset.is_some_and(|id| !valid_asset(id)) {
        return Err(SaveError::Invalid);
    }
    let header = posters::inspect(bytes)?;
    // The tag identifies the bytes. A new asset name can change provenance
    // without invalidating the client's cached image. Filling in missing
    // dimensions alone also leaves the modification time unchanged.
    sqlx::query(
        "INSERT INTO item_artwork AS a(item_id,kind,source,asset,format,data,width,height)
         VALUES($1,$2,coalesce($3::text,'manual'),$4,$5,$6,$7,$8)
         ON CONFLICT(item_id,kind,source) DO UPDATE
         SET asset=excluded.asset,format=excluded.format,data=excluded.data,
             width=excluded.width,height=excluded.height,
             tag=CASE WHEN a.data=excluded.data THEN a.tag ELSE excluded.tag END,
             updated_at=CASE WHEN a.width IS NULL AND a.asset IS NOT DISTINCT FROM excluded.asset
                                  AND a.data=excluded.data THEN a.updated_at ELSE excluded.updated_at END
         WHERE a.width IS NULL OR a.asset IS DISTINCT FROM excluded.asset OR a.data<>excluded.data",
    )
    .bind(item)
    .bind(kind)
    .bind(provider)
    .bind(asset)
    .bind(header.format)
    .bind(bytes)
    .bind(i32::from(header.width))
    .bind(i32::from(header.height))
    .execute(db)
    .await?;
    Ok(())
}

/// Pin exactly the image the administrator saw. Its tag identifies the bytes
/// and stays valid when the selected source changes to manual.
pub async fn lock(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    kind: Kind,
    expected_tag: Uuid,
) -> Result<(), Error> {
    // Take the exclusive item lock before reading the selection. This waits
    // for both ordinary and identified refreshes, even by another admin.
    let (mut tx, _) = metadata::edit(pool, actor, item).await?;
    let legacy: Option<Vec<u8>> = sqlx::query_scalar(
        "INSERT INTO item_artwork AS manual(item_id,kind,source,format,data,tag,width,height)
         SELECT a.item_id,a.kind,'manual',a.format,a.data,a.tag,a.width,a.height
         FROM gms_selected_artwork s
         JOIN item_artwork a USING(item_id,kind,source,tag)
         JOIN gms_available_items($1) i ON i.id=s.item_id
         WHERE i.id=$2 AND s.kind=$3 AND s.tag=$4
         ON CONFLICT(item_id,kind,source) DO UPDATE SET tag=excluded.tag
         WHERE manual.tag=excluded.tag
         RETURNING CASE WHEN manual.width IS NULL THEN manual.data END",
    )
    .bind(actor)
    .bind(item)
    .bind(kind)
    .bind(expected_tag)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Invalid)?;
    // Keep pre-upgrade locks valid even for images with unreadable headers.
    if let Some(bytes) = legacy
        && let Ok(header) = posters::inspect(&bytes)
    {
        sqlx::query(
            "UPDATE item_artwork SET width=$3,height=$4
             WHERE item_id=$1 AND kind=$2 AND source='manual'",
        )
        .bind(item)
        .bind(kind)
        .bind(i32::from(header.width))
        .bind(i32::from(header.height))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Reject an older form if the manual image was replaced or released.
pub async fn unlock_if_current(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    kind: Kind,
    expected_tag: Uuid,
) -> Result<(), Error> {
    release(pool, actor, item, kind, Some(expected_tag)).await
}

/// Release only this manual selection, keeping all imported images.
pub async fn unlock(pool: &PgPool, actor: Uuid, item: Uuid, kind: Kind) -> Result<(), Error> {
    release(pool, actor, item, kind, None).await
}

async fn release(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    kind: Kind,
    expected_tag: Option<Uuid>,
) -> Result<(), Error> {
    let mut tx = edit(pool, actor, item).await?;
    let removed = sqlx::query(
        "DELETE FROM item_artwork WHERE item_id=$1 AND kind=$2 AND source='manual'
         AND ($3::uuid IS NULL OR tag=$3)",
    )
    .bind(item)
    .bind(kind)
    .bind(expected_tag)
    .execute(&mut *tx)
    .await?;
    if expected_tag.is_some() && removed.rows_affected() == 0 {
        return Err(Error::Invalid);
    }
    tx.commit().await?;
    Ok(())
}

/// Return the selected images in display order, or None for an unavailable item.
/// Only pre-upgrade rows require the image body. Skip unreadable legacy images.
pub async fn infos(pool: &PgPool, actor: Uuid, item: Uuid) -> sqlx::Result<Option<Vec<Info>>> {
    let rows = sqlx::query(
        "SELECT a.tag,a.kind,a.width,a.height,octet_length(a.data) AS size,
                CASE WHEN a.width IS NULL THEN a.data END AS legacy
         FROM gms_available_items($1) i
         LEFT JOIN gms_selected_artwork s ON s.item_id=i.id
         LEFT JOIN item_artwork a ON (a.item_id,a.kind,a.source)=(s.item_id,s.kind,s.source)
         WHERE i.id=$2
         ORDER BY a.kind='primary' DESC",
    )
    .bind(actor)
    .bind(item)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut images = Vec::new();
    for row in rows {
        let Some(tag) = row.try_get::<Option<Uuid>, _>("tag")? else {
            continue;
        };
        let (width, height) = if let Some(bytes) = row.try_get::<Option<&[u8]>, _>("legacy")? {
            let Ok(size) = posters::dimensions(bytes) else {
                continue;
            };
            size
        } else {
            // Both columns are constrained to 1..=8192.
            (
                row.try_get::<i32, _>("width")?.cast_unsigned(),
                row.try_get::<i32, _>("height")?.cast_unsigned(),
            )
        };
        images.push(Info {
            tag,
            kind: row.try_get("kind")?,
            width,
            height,
            size: row.try_get("size")?,
        });
    }
    Ok(Some(images))
}

/// Read availability, authorization and the selected image in one snapshot.
/// Leave the image body in PostgreSQL for metadata-only requests.
pub async fn get(
    pool: &PgPool,
    actor: Uuid,
    item: Uuid,
    kind: Kind,
    include_data: bool,
) -> sqlx::Result<Option<Image>> {
    sqlx::query_as(
        r#"SELECT a.tag,a.format,octet_length(a.data) AS length,
                  CASE WHEN $4 THEN a.data END AS data,a.source,a.asset,
                  to_char(a.updated_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS updated_at
           FROM gms_available_items($1) i
           JOIN gms_selected_artwork s ON s.item_id=i.id
           JOIN item_artwork a ON (a.item_id,a.kind,a.source)=(s.item_id,s.kind,s.source)
           WHERE i.id=$2 AND s.kind=$3"#,
    )
    .bind(actor)
    .bind(item)
    .bind(kind)
    .bind(include_data)
    .fetch_optional(pool)
    .await
}
