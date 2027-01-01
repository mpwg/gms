// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ordered playlists with independent sharing and catalog access.

use std::collections::HashSet;

use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::browse;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("playlist access denied")]
    Forbidden,
    #[error("playlist not found")]
    Missing,
    #[error("invalid playlist change")]
    Invalid,
    #[error("playlist storage unavailable")]
    Database(#[from] sqlx::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Share {
    pub user_id: Uuid,
    pub can_edit: bool,
}

#[derive(Debug, Default)]
pub struct Changes {
    pub name: Option<String>,
    pub items: Option<Vec<Uuid>>,
    pub public: Option<bool>,
    pub shares: Option<Vec<Share>>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Playlist {
    pub id: Uuid,
    pub owner: Uuid,
    pub name: String,
    pub items: Vec<Uuid>,
    pub public: bool,
    pub shares: Vec<Share>,
}

#[derive(Debug)]
pub enum Edit {
    Add {
        ids: Vec<Uuid>,
        position: Option<u32>,
    },
    Remove(Vec<Uuid>),
    Move {
        item: Uuid,
        index: u32,
    },
}

async fn begin(pool: &PgPool, actor: Uuid) -> Result<Transaction<'_, Postgres>, Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT id FROM users WHERE id=$1 AND enabled FOR SHARE")
        .bind(actor)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Forbidden)?;
    Ok(tx)
}

enum Access {
    Read,
    Edit,
    Owner,
}

#[derive(sqlx::FromRow)]
struct Header {
    owner: Uuid,
    name: String,
    public: bool,
}

// Every edit, including replacing or revoking a share, takes the same row
// lock. Re-read permissions after waiting for any earlier edits to commit.
async fn open(
    db: &mut PgConnection,
    actor: Uuid,
    id: Uuid,
    access: Access,
) -> Result<Header, Error> {
    let query = match access {
        Access::Read => {
            "SELECT owner_id AS owner,name,is_public AS public FROM playlists WHERE id=$1 FOR SHARE"
        }
        Access::Edit | Access::Owner => {
            "SELECT owner_id AS owner,name,is_public AS public FROM playlists WHERE id=$1 FOR UPDATE"
        }
    };
    let header = sqlx::query_as::<_, Header>(query)
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Missing)?;
    if actor == header.owner {
        return Ok(header);
    }
    match access {
        Access::Owner => return Err(Error::Forbidden),
        Access::Read if header.public => return Ok(header),
        _ => {}
    }
    let edit: Option<bool> = sqlx::query_scalar(
        "SELECT can_edit FROM playlist_shares WHERE playlist_id=$1 AND user_id=$2",
    )
    .bind(id)
    .bind(actor)
    .fetch_optional(db)
    .await?;
    match (access, edit) {
        (Access::Read, None) => Err(Error::Missing),
        (Access::Edit, None | Some(false)) => Err(Error::Forbidden),
        _ => Ok(header),
    }
}

/// A reader sees only the currently available items in their own catalog.
/// Only the owner sees all shares. Others see at most their own permission.
pub async fn read(pool: &PgPool, actor: Uuid, id: Uuid) -> Result<Playlist, Error> {
    let mut tx = begin(pool, actor).await?;
    let Header {
        owner,
        name,
        public,
    } = open(&mut tx, actor, id, Access::Read).await?;
    let items = sqlx::query_scalar(
        "SELECT e.item_id FROM playlist_items e JOIN gms_available_items($1) i ON i.id=e.item_id
         WHERE e.playlist_id=$2 ORDER BY e.position",
    )
    .bind(actor)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let shares = sqlx::query_as(
        "SELECT user_id,can_edit FROM playlist_shares
         WHERE playlist_id=$1 AND ($2 OR user_id=$3) ORDER BY user_id",
    )
    .bind(id)
    .bind(owner == actor)
    .bind(actor)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Playlist {
        id,
        owner,
        name,
        public,
        items,
        shares,
    })
}

/// Count and page visible occurrences in one catalog snapshot, including repeats.
pub async fn page(
    pool: &PgPool,
    actor: Uuid,
    id: Uuid,
    start: u32,
    limit: Option<u32>,
) -> Result<browse::Page, Error> {
    let mut tx = begin(pool, actor).await?;
    open(&mut tx, actor, id, Access::Read).await?;
    let rows = sqlx::query(
        "WITH visible AS (
             SELECT e.position,i.* FROM playlist_items e
             JOIN gms_catalog_entries($1) i ON i.id=e.item_id
             WHERE e.playlist_id=$2
         ), page AS (
             SELECT * FROM visible ORDER BY position LIMIT $3 OFFSET $4
         )
         SELECT counts.total,i.*,
                gms_item_sort_name(i.kind,i.index_number,i.parent_index_number,i.name,m.sort_title) AS sort_name,
                coalesce(m.genres,'{}'::text[]) AS genres,
                coalesce(m.year,extract(year FROM i.premiere_at AT TIME ZONE 'UTC')::integer)
                    AS production_year
         FROM (SELECT count(*) AS total FROM visible) counts
         LEFT JOIN page i ON true
         LEFT JOIN LATERAL gms_item_categories(i.id,i.library_id,i.kind) m ON i.kind IN ('movie','series')
         ORDER BY i.position",
    )
    .bind(actor)
    .bind(id)
    .bind(limit.map(i64::from))
    .bind(i64::from(start))
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(browse::page_from_rows(rows)?)
}

fn name(value: &str) -> Result<&str, Error> {
    let value = value.trim();
    if value.is_empty() || value.contains('\0') {
        return Err(Error::Invalid);
    }
    Ok(value)
}

pub async fn create(pool: &PgPool, actor: Uuid, changes: Changes) -> Result<Uuid, Error> {
    let mut tx = begin(pool, actor).await?;
    let name = name(changes.name.as_deref().ok_or(Error::Invalid)?)?;
    let id = sqlx::query_scalar(
        "INSERT INTO playlists(owner_id,name,is_public) VALUES($1,$2,$3) RETURNING id",
    )
    .bind(actor)
    .bind(name)
    .bind(changes.public.unwrap_or_default())
    .fetch_one(&mut *tx)
    .await?;
    if let Some(items) = changes.items {
        rewrite(&mut tx, actor, id, Mutation::Replace(items)).await?;
    }
    if let Some(shares) = changes.shares {
        save_shares(&mut tx, actor, id, &shares).await?;
    }
    tx.commit().await?;
    Ok(id)
}

pub async fn update(pool: &PgPool, actor: Uuid, id: Uuid, changes: Changes) -> Result<(), Error> {
    let mut tx = begin(pool, actor).await?;
    let metadata = changes.name.is_some() || changes.public.is_some();
    let access = if metadata || changes.shares.is_some() {
        Access::Owner
    } else {
        Access::Edit
    };
    open(&mut tx, actor, id, access).await?;
    if metadata {
        sqlx::query(
            "UPDATE playlists SET name=coalesce($2,name), is_public=coalesce($3,is_public)
             WHERE id=$1",
        )
        .bind(id)
        .bind(changes.name.as_deref().map(name).transpose()?)
        .bind(changes.public)
        .execute(&mut *tx)
        .await?;
    }
    if let Some(items) = changes.items {
        rewrite(&mut tx, actor, id, Mutation::Replace(items)).await?;
    }
    if let Some(shares) = changes.shares {
        sqlx::query("DELETE FROM playlist_shares WHERE playlist_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        save_shares(&mut tx, actor, id, &shares).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn share(
    pool: &PgPool,
    actor: Uuid,
    id: Uuid,
    user: Uuid,
    can_edit: Option<bool>,
) -> Result<(), Error> {
    let mut tx = begin(pool, actor).await?;
    open(&mut tx, actor, id, Access::Owner).await?;
    if let Some(can_edit) = can_edit {
        save_shares(
            &mut tx,
            actor,
            id,
            &[Share {
                user_id: user,
                can_edit,
            }],
        )
        .await?;
    } else {
        sqlx::query("DELETE FROM playlist_shares WHERE playlist_id=$1 AND user_id=$2")
            .bind(id)
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn save_shares(
    db: &mut PgConnection,
    owner: Uuid,
    id: Uuid,
    shares: &[Share],
) -> Result<(), Error> {
    let mut unique = HashSet::new();
    if shares
        .iter()
        .any(|s| s.user_id == owner || !unique.insert(s.user_id))
    {
        return Err(Error::Invalid);
    }
    let (users, rights): (Vec<_>, Vec<_>) = shares.iter().map(|s| (s.user_id, s.can_edit)).unzip();
    let saved = sqlx::query(
        "INSERT INTO playlist_shares(playlist_id,user_id,can_edit)
         SELECT $1,u.id,s.can_edit FROM unnest($2::uuid[],$3::boolean[]) s(user_id,can_edit)
         JOIN users u ON u.id=s.user_id AND u.enabled
         ON CONFLICT (playlist_id,user_id) DO UPDATE SET can_edit=excluded.can_edit",
    )
    .bind(id)
    .bind(users)
    .bind(rights)
    .execute(db)
    .await?;
    if saved.rows_affected() != shares.len() as u64 {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub async fn edit(pool: &PgPool, actor: Uuid, id: Uuid, change: Edit) -> Result<(), Error> {
    let mut tx = begin(pool, actor).await?;
    open(&mut tx, actor, id, Access::Edit).await?;
    rewrite(&mut tx, actor, id, Mutation::Edit(change)).await?;
    tx.commit().await?;
    Ok(())
}

enum Mutation {
    Edit(Edit),
    Replace(Vec<Uuid>),
}

impl Mutation {
    fn additions(&self) -> &[Uuid] {
        match self {
            Self::Replace(ids) | Self::Edit(Edit::Add { ids, .. }) => ids,
            Self::Edit(Edit::Remove(_) | Edit::Move { .. }) => &[],
        }
    }

    fn apply(
        self,
        mut items: Vec<Uuid>,
        visible: &HashSet<Uuid>,
    ) -> Result<Option<Vec<Uuid>>, Error> {
        if self.additions().iter().any(|id| !visible.contains(id)) {
            return Err(Error::Invalid);
        }
        let indices = items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| visible.contains(item).then_some(index));
        let replacements = match self {
            Self::Edit(Edit::Add { ids, position }) => {
                // Inserting before an existing occurrence must not reorder
                // the other occurrences on either side of hidden titles.
                let at = match position {
                    Some(i) => indices
                        .chain([items.len()])
                        .nth(i as usize)
                        .ok_or(Error::Invalid)?,
                    None => items.len(),
                };
                items.splice(at..at, ids);
                return Ok(Some(items));
            }
            Self::Edit(Edit::Remove(ids)) => {
                let remove: HashSet<_> = ids.into_iter().collect();
                let before = items.len();
                items.retain(|i| !visible.contains(i) || !remove.contains(i));
                return Ok((items.len() != before).then_some(items));
            }
            Self::Edit(Edit::Move { item, index }) => {
                let mut selected: Vec<_> = indices.map(|i| items[i]).collect();
                let index = index as usize;
                if index >= selected.len() {
                    return Err(Error::Invalid);
                }
                let from = selected
                    .iter()
                    .position(|&i| i == item)
                    .ok_or(Error::Invalid)?;
                selected.remove(from);
                selected.insert(index, item);
                selected
            }
            Self::Replace(ids) => ids,
        };
        // Moving and replacing titles both fill the visible slots in order.
        // Never discard an inaccessible occurrence, even on a full replacement.
        let mut replacements = replacements.into_iter();
        let mut result = Vec::with_capacity(items.len());
        for item in items {
            if visible.contains(&item) {
                result.extend(replacements.next());
            } else {
                result.push(item);
            }
        }
        result.extend(replacements);
        Ok(Some(result))
    }
}

// Use the same catalog snapshot for the original and proposed occurrences.
// Hold existing grants until commit so revocation serializes with the edit.
async fn rewrite(
    db: &mut PgConnection,
    actor: Uuid,
    id: Uuid,
    change: Mutation,
) -> Result<(), Error> {
    sqlx::query("SELECT FROM library_grants WHERE user_id=$1 FOR SHARE")
        .bind(actor)
        .execute(&mut *db)
        .await?;
    let items = sqlx::query_scalar(
        "SELECT item_id FROM playlist_items WHERE playlist_id=$1 ORDER BY position",
    )
    .bind(id)
    .fetch_all(&mut *db)
    .await?;
    let visible: HashSet<Uuid> = sqlx::query_scalar(
        "SELECT id FROM gms_available_items($1) WHERE id = ANY($2::uuid[] || $3::uuid[])",
    )
    .bind(actor)
    .bind(&items)
    .bind(change.additions())
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .collect();
    let Some(result) = change.apply(items, &visible)? else {
        return Ok(());
    };
    sqlx::query("DELETE FROM playlist_items WHERE playlist_id=$1")
        .bind(id)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "INSERT INTO playlist_items(playlist_id,position,item_id)
         SELECT $1,ord-1,item FROM unnest($2::uuid[]) WITH ORDINALITY t(item,ord)",
    )
    .bind(id)
    .bind(result)
    .execute(db)
    .await?;
    Ok(())
}
