// SPDX-License-Identifier: AGPL-3.0-or-later

//! Catalog operations for trusted importers. Pass the caller's transaction to
//! apply all relationships for a scan together. Callers authorize each library
//! and resolve filesystem paths within its approved roots before importing.

use sqlx::PgConnection;
use uuid::Uuid;

mod roots;
pub use roots::{RootError, change_root};

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum ItemKind {
    Movie,
    Series,
    Season,
    Episode,
}

#[derive(Debug, Clone, Copy)]
pub enum Item {
    Movie,
    Series,
    Season { series_id: Uuid, number: i32 },
    Episode { season_id: Uuid, number: i32 },
}

/// Top-level items are never matched by title. A season or episode is
/// identified by its number within its already identified parent.
pub async fn create_item(
    db: &mut PgConnection,
    library_id: Uuid,
    item: Item,
    name: &str,
) -> sqlx::Result<Uuid> {
    let (kind, parent, index) = match item {
        Item::Movie => (ItemKind::Movie, None, None),
        Item::Series => (ItemKind::Series, None, None),
        Item::Season { series_id, number } => (ItemKind::Season, Some(series_id), Some(number)),
        Item::Episode { season_id, number } => (ItemKind::Episode, Some(season_id), Some(number)),
    };
    sqlx::query_scalar(
        "INSERT INTO items(library_id,kind,name,parent_id,index_number) VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT (parent_id,index_number) DO UPDATE SET name=EXCLUDED.name
         WHERE items.library_id=EXCLUDED.library_id AND items.kind=EXCLUDED.kind
         RETURNING id",
    )
    .bind(library_id)
    .bind(kind)
    .bind(name)
    .bind(parent)
    .bind(index)
    .fetch_one(db)
    .await
}

/// Match only an explicitly identified cut of the same item.
pub async fn edition(db: &mut PgConnection, item_id: Uuid, name: &str) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "INSERT INTO editions(library_id,item_id,item_kind,name)
         SELECT library_id,id,kind,$2 FROM items WHERE id=$1
         ON CONFLICT (item_id,name) DO UPDATE SET name=EXCLUDED.name RETURNING id",
    )
    .bind(item_id)
    .bind(name)
    .fetch_one(db)
    .await
}

pub async fn register_root(
    db: &mut PgConnection,
    library_id: Uuid,
    path: &str,
) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "INSERT INTO media_roots(library_id,path) VALUES ($1,$2)
         ON CONFLICT (path) DO UPDATE SET path=EXCLUDED.path
         WHERE media_roots.library_id=EXCLUDED.library_id RETURNING id",
    )
    .bind(library_id)
    .bind(path)
    .fetch_one(db)
    .await
}

/// Reuse a file ID only after the importer has established its identity.
pub async fn save_file(
    db: &mut PgConnection,
    library_id: Uuid,
    root_id: Uuid,
    file_id: Uuid,
    relative_path: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO media_files(id,library_id,root_id,relative_path) VALUES ($1,$2,$3,$4)
         ON CONFLICT (id) DO UPDATE SET root_id=EXCLUDED.root_id,
             relative_path=EXCLUDED.relative_path, available=true
         WHERE media_files.library_id=EXCLUDED.library_id RETURNING id",
    )
    .bind(file_id)
    .bind(library_id)
    .bind(root_id)
    .bind(relative_path)
    .fetch_one(db)
    .await?;
    Ok(())
}

pub async fn link_file(db: &mut PgConnection, edition_id: Uuid, file_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO edition_files(library_id,edition_id,file_id)
         VALUES ((SELECT library_id FROM editions WHERE id=$1),$1,$2)
         ON CONFLICT (edition_id,file_id) DO NOTHING",
    )
    .bind(edition_id)
    .bind(file_id)
    .execute(db)
    .await?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Choice {
    pub edition_id: Uuid,
    pub edition_name: String,
    pub file_id: Uuid,
    pub root_id: Uuid,
    pub relative_path: String,
}

pub async fn choices(
    db: &mut PgConnection,
    library_id: Uuid,
    item_id: Uuid,
) -> sqlx::Result<Vec<Choice>> {
    sqlx::query_as(
        "SELECT e.id AS edition_id, e.name AS edition_name, f.id AS file_id,
                f.root_id, f.relative_path
         FROM editions e JOIN gms_active_files ef ON e.id=ef.edition_id
         JOIN media_files f ON f.id=ef.file_id
         WHERE e.library_id=$1 AND e.item_id=$2 AND f.available
         ORDER BY e.name, f.id",
    )
    .bind(library_id)
    .bind(item_id)
    .fetch_all(db)
    .await
}

#[derive(Debug, Clone, Copy)]
pub struct ExternalId<'a> {
    pub source: &'a str,
    pub instance: &'a str,
    pub kind: ItemKind,
    pub value: &'a str,
}

pub async fn save_external_id(
    db: &mut PgConnection,
    item_id: Uuid,
    key: ExternalId<'_>,
) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "INSERT INTO external_ids(library_id,item_id,source,instance,kind,external_id)
         SELECT library_id,id,$2,$3,$4,$5 FROM items WHERE id=$1
         ON CONFLICT (library_id,source,instance,kind,external_id)
         DO UPDATE SET item_id=EXCLUDED.item_id
         WHERE external_ids.item_id=EXCLUDED.item_id RETURNING id",
    )
    .bind(item_id)
    .bind(key.source)
    .bind(key.instance)
    .bind(key.kind)
    .bind(key.value)
    .fetch_one(db)
    .await
}

pub async fn find_item(
    db: &mut PgConnection,
    library_id: Uuid,
    key: ExternalId<'_>,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT item_id FROM external_ids WHERE library_id=$1 AND source=$2
         AND instance=$3 AND kind=$4 AND external_id=$5",
    )
    .bind(library_id)
    .bind(key.source)
    .bind(key.instance)
    .bind(key.kind)
    .bind(key.value)
    .fetch_optional(db)
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
    Other,
}

#[derive(Debug)]
pub struct Track<'a> {
    pub number: i64,
    pub kind: TrackKind,
    pub codec: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub language: Option<&'a str>,
    pub name: Option<&'a str>,
    pub enabled: Option<bool>,
    pub original: Option<bool>,
    pub is_default: Option<bool>,
    pub forced: Option<bool>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub audio: Option<&'a gms_media::Audio>,
}

pub async fn save_track(
    db: &mut PgConnection,
    file_id: Uuid,
    track: &Track<'_>,
) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "INSERT INTO tracks(file_id,number,kind,codec,profile,language,name,enabled,original,
                            is_default,forced,width,height,channels,sample_rate)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)
         ON CONFLICT (file_id,number) DO UPDATE SET
           kind=EXCLUDED.kind, codec=EXCLUDED.codec, profile=EXCLUDED.profile,
           language=EXCLUDED.language, name=EXCLUDED.name, enabled=EXCLUDED.enabled,
           original=EXCLUDED.original, is_default=EXCLUDED.is_default, forced=EXCLUDED.forced,
           width=EXCLUDED.width, height=EXCLUDED.height,
           channels=EXCLUDED.channels, sample_rate=EXCLUDED.sample_rate RETURNING id",
    )
    .bind(file_id)
    .bind(track.number)
    .bind(track.kind)
    .bind(track.codec)
    .bind(track.profile)
    .bind(track.language)
    .bind(track.name)
    .bind(track.enabled)
    .bind(track.original)
    .bind(track.is_default)
    .bind(track.forced)
    .bind(track.width)
    .bind(track.height)
    .bind(track.audio.and_then(|a| a.channels).map(i64::from))
    .bind(track.audio.and_then(|a| a.sample_rate).map(i64::from))
    .fetch_one(db)
    .await
}
