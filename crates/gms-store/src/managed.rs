// SPDX-License-Identifier: AGPL-3.0-or-later

//! Transactional imports from administrator-configured media managers.
//! Paths from services only select existing, scanned rows.

use gms_arr::paths;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    accounts::{AccountError, admin_transaction},
    catalog::{self, ExternalId, Item, ItemKind},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Service {
    Radarr,
    Sonarr,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub linked: usize,
    pub unresolved: usize,
    pub absent: usize,
}

#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    #[error("administrator access required")]
    Forbidden,
    #[error("invalid service, library or media root")]
    Invalid,
    #[error("service assignment conflicts with the catalog")]
    Conflict,
    #[error("invalid service response")]
    Response(#[from] gms_arr::SnapshotError),
    #[error("catalog storage unavailable")]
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
            .is_some_and(|db| db.is_unique_violation())
        {
            Self::Conflict
        } else {
            Self::Database
        }
    }
}

/// Each registration creates a new namespace, even within a shared library.
pub async fn register(
    pool: &PgPool,
    actor: Uuid,
    library: Uuid,
    service: Service,
) -> Result<Uuid, Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    let kind = match service {
        Service::Radarr => "movies",
        Service::Sonarr => "shows",
    };
    let id = sqlx::query_scalar(
        "INSERT INTO managed_instances(library_id,service)
        SELECT id,$2 FROM libraries WHERE id=$1 AND kind=$3 RETURNING id",
    )
    .bind(library)
    .bind(service)
    .bind(kind)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Invalid)?;
    tx.commit().await?;
    Ok(id)
}

#[derive(sqlx::FromRow)]
struct Root {
    root_id: Uuid,
    remote: String,
}

struct Import<'a> {
    tx: Transaction<'a, Postgres>,
    library: Uuid,
    instance: Uuid,
    source: &'static str,
    namespace: String,
    roots: Vec<Root>,
    report: Report,
}

async fn locked_roots(
    tx: &mut Transaction<'_, Postgres>,
    instance: Uuid,
    expected: Option<Service>,
) -> Result<(Uuid, Vec<Root>), Error> {
    let library = sqlx::query_scalar(
        "SELECT library_id FROM managed_instances
        WHERE id=$1 AND ($2::text IS NULL OR service=$2) FOR UPDATE",
    )
    .bind(instance)
    .bind(expected)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    // Scans publish under the root lock. Always lock roots in the same
    // order before either operation takes individual file locks.
    let roots = sqlx::query_as(
        "SELECT m.root_id,m.remote FROM managed_roots m
            JOIN media_roots r ON r.id=m.root_id WHERE m.instance_id=$1
            ORDER BY r.id FOR NO KEY UPDATE OF r",
    )
    .bind(instance)
    .fetch_all(&mut **tx)
    .await?;
    Ok((library, roots))
}

/// Shared paths require the same explicit approval as translated paths.
pub async fn map_root(
    pool: &PgPool,
    actor: Uuid,
    instance: Uuid,
    remote: &str,
    root: Uuid,
) -> Result<(), Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    paths::validate_directory(remote).map_err(|_| Error::Invalid)?;
    let (library, roots) = locked_roots(&mut tx, instance, None).await?;
    for old in roots {
        if old.remote == remote && old.root_id == root {
            return Ok(tx.commit().await?);
        }
        let path = std::path::Path::new(remote);
        if old.root_id == root
            || path.starts_with(&old.remote)
            || std::path::Path::new(&old.remote).starts_with(path)
        {
            return Err(Error::Conflict);
        }
    }
    let inserted = sqlx::query(
        "INSERT INTO managed_roots(library_id,instance_id,root_id,remote)
        SELECT library_id,$2,id,$4 FROM media_roots WHERE library_id=$1 AND id=$3",
    )
    .bind(library)
    .bind(instance)
    .bind(root)
    .bind(remote)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::Invalid);
    }
    Ok(tx.commit().await?)
}

impl<'a> Import<'a> {
    async fn begin(
        pool: &'a PgPool,
        actor: Uuid,
        instance: Uuid,
        service: Service,
    ) -> Result<Self, Error> {
        let mut tx = admin_transaction(pool, actor).await?;
        let (library, roots) = locked_roots(&mut tx, instance, Some(service)).await?;
        let source = match service {
            Service::Radarr => "radarr",
            Service::Sonarr => "sonarr",
        };
        Ok(Self {
            tx,
            library,
            instance,
            source,
            namespace: instance.simple().to_string(),
            roots,
            report: Report::default(),
        })
    }

    async fn item(&mut self, model: Item, value: &str, title: &str) -> Result<Uuid, Error> {
        let (kind, parent, index) = match model {
            Item::Movie => (ItemKind::Movie, None, None),
            Item::Series => (ItemKind::Series, None, None),
            Item::Season { series_id, number } => (ItemKind::Season, Some(series_id), Some(number)),
            Item::Episode { season_id, number } => {
                (ItemKind::Episode, Some(season_id), Some(number))
            }
        };
        let key = ExternalId {
            source: self.source,
            instance: &self.namespace,
            kind,
            value,
        };
        let db = &mut *self.tx;
        if let Some(id) = catalog::find_item(db, self.library, key).await? {
            // Moving an episode to a different parent or slot needs review.
            let updated = sqlx::query(
                "UPDATE items SET name=$2 WHERE id=$1 AND parent_id IS NOT DISTINCT FROM $3
                AND index_number IS NOT DISTINCT FROM $4",
            )
            .bind(id)
            .bind(title)
            .bind(parent)
            .bind(index)
            .execute(db)
            .await?;
            if updated.rows_affected() != 1 {
                return Err(Error::Conflict);
            }
            return Ok(id);
        }
        // An occupied slot is not evidence that the remote identity matches.
        if let Some(parent) = parent
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM items WHERE parent_id=$1 AND index_number=$2)",
            )
            .bind(parent)
            .bind(index)
            .fetch_one(&mut *db)
            .await?
        {
            return Err(Error::Conflict);
        }
        let id = catalog::create_item(db, self.library, model, title).await?;
        catalog::save_external_id(db, id, key).await?;
        Ok(id)
    }

    async fn resolve(&mut self, path: &str) -> Result<Option<Uuid>, Error> {
        let mut matches = self.roots.iter().filter_map(|root| {
            paths::relative_file(&root.remote, path)
                .ok()
                .map(|relative| (root.root_id, relative))
        });
        let Some((root, relative)) = matches.next() else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err(Error::Conflict);
        }
        Ok(sqlx::query_scalar(
            "SELECT id FROM media_files WHERE root_id=$1 AND relative_path=$2
            AND library_id=$3 AND available AND fs_device IS NOT NULL FOR UPDATE",
        )
        .bind(root)
        .bind(relative)
        .bind(self.library)
        .fetch_optional(&mut *self.tx)
        .await?)
    }

    async fn withdraw(&mut self, item: Uuid, replacement: Option<Uuid>) -> Result<(), Error> {
        sqlx::query(
            "WITH old AS (
            DELETE FROM managed_sources WHERE instance_id=$1 AND item_id=$2
                AND file_id IS DISTINCT FROM $3 RETURNING edition_id,file_id
        )
        UPDATE edition_files f SET retired=true FROM old
          WHERE f.edition_id=old.edition_id AND f.file_id=old.file_id",
        )
        .bind(self.instance)
        .bind(item)
        .bind(replacement)
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    async fn attach(&mut self, item: Uuid, source: Option<(i32, &str)>) -> Result<(), Error> {
        let Some((remote, path)) = source else {
            self.withdraw(item, None).await?;
            self.report.absent += 1;
            return Ok(());
        };
        let Some(file) = self.resolve(path).await? else {
            self.report.unresolved += 1;
            return Ok(());
        };
        self.withdraw(item, Some(file)).await?;
        let db = &mut *self.tx;
        let approved = sqlx::query_scalar(
            "SELECT edition_id FROM confirmed_cuts
            WHERE instance_id=$1 AND item_id=$2 AND file_id=$3",
        )
        .bind(self.instance)
        .bind(item)
        .bind(file)
        .fetch_optional(&mut *db)
        .await?;
        let edition = match approved {
            Some(id) => id,
            None => catalog::edition(db, item, &format!("Source {}", file.simple())).await?,
        };
        activate(db, edition, file).await?;
        sqlx::query("INSERT INTO managed_sources(library_id,instance_id,item_id,edition_id,file_id,remote_file_id)
           VALUES ($1,$2,$3,$4,$5,$6)
           ON CONFLICT (instance_id,item_id) DO UPDATE SET remote_file_id=EXCLUDED.remote_file_id,
              edition_id=EXCLUDED.edition_id,file_id=EXCLUDED.file_id")
           .bind(self.library).bind(self.instance).bind(item).bind(edition).bind(file).bind(remote).execute(db).await?;
        self.report.linked += 1;
        Ok(())
    }

    async fn finish(self) -> Result<Report, Error> {
        self.tx.commit().await?;
        Ok(self.report)
    }
}

/// Apply a validated Radarr snapshot. Missing rows do not imply deletion.
pub async fn radarr(
    pool: &PgPool,
    actor: Uuid,
    instance: Uuid,
    movies: &[u8],
    files: &[u8],
) -> Result<Report, Error> {
    let rows = gms_arr::radarr::snapshot(movies, files)?;
    let mut import = Import::begin(pool, actor, instance, Service::Radarr).await?;
    for movie in rows {
        let id = import
            .item(Item::Movie, &movie.id.get().to_string(), &movie.title)
            .await?;
        import
            .attach(
                id,
                movie.file.as_ref().map(|f| (f.id.get(), f.path.as_str())),
            )
            .await?;
    }
    import.finish().await
}

/// Import one instance's series and the episodes in the supplied lists.
pub async fn sonarr(
    pool: &PgPool,
    actor: Uuid,
    instance: Uuid,
    series: &[u8],
    episodes: &[u8],
    files: &[u8],
) -> Result<Report, Error> {
    let rows = gms_arr::sonarr::snapshot(series, episodes, files)?;
    let mut import = Import::begin(pool, actor, instance, Service::Sonarr).await?;
    for show in rows {
        let series_id = import
            .item(Item::Series, &show.id.get().to_string(), &show.title)
            .await?;
        let mut seasons = std::collections::BTreeMap::new();
        for ep in show.episodes {
            let number = ep.season_number;
            let season_id = match seasons.entry(number) {
                std::collections::btree_map::Entry::Occupied(slot) => *slot.get(),
                std::collections::btree_map::Entry::Vacant(slot) => {
                    let id = import
                        .item(
                            Item::Season { series_id, number },
                            &format!("{}:{number}", show.id.get()),
                            &format!("Season {number}"),
                        )
                        .await?;
                    *slot.insert(id)
                }
            };
            let id = import
                .item(
                    Item::Episode {
                        season_id,
                        number: ep.episode_number,
                    },
                    &ep.id.get().to_string(),
                    &ep.title,
                )
                .await?;
            import
                .attach(id, ep.file.as_ref().map(|f| (f.id.get(), f.path.as_str())))
                .await?;
        }
    }
    import.finish().await
}

// Only an explicit assignment from the owning service can re-open a
// withdrawn link. An ordinary scan or catalog insert must leave it closed.
async fn activate(db: &mut sqlx::PgConnection, edition: Uuid, file: Uuid) -> Result<(), Error> {
    catalog::link_file(db, edition, file).await?;
    sqlx::query(
        "UPDATE edition_files SET retired=false WHERE edition_id=$1 AND file_id=$2 AND retired",
    )
    .bind(edition)
    .bind(file)
    .execute(db)
    .await?;
    Ok(())
}

/// Confirm that the current scanned replacement belongs to an earlier
/// cut of this item. Never move a report, or merge two played editions.
pub async fn confirm_cut(
    pool: &PgPool,
    actor: Uuid,
    instance: Uuid,
    item: Uuid,
    file: Uuid,
    edition: Uuid,
) -> Result<(), Error> {
    let mut tx = admin_transaction(pool, actor).await?;
    let (library, _) = locked_roots(&mut tx, instance, None).await?;
    let current:Uuid=sqlx::query_scalar(
        "SELECT s.edition_id FROM managed_sources s JOIN media_files f ON f.id=s.file_id
         JOIN gms_active_files a ON a.file_id=s.file_id AND a.edition_id=s.edition_id
         WHERE s.instance_id=$1 AND s.item_id=$2 AND s.file_id=$3 AND f.available AND NOT f.needs_review
         FOR UPDATE OF s")
        .bind(instance).bind(item).bind(file).fetch_optional(&mut *tx).await?.ok_or(Error::Conflict)?;
    if current == edition {
        return Ok(tx.commit().await?);
    }
    let locked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM editions WHERE item_id=$1 AND id=ANY($2) ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(item)
    .bind([current, edition])
    .fetch_all(&mut *tx)
    .await?;
    if locked.len() != 2
        || sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM playback_sessions WHERE edition_id=$1)
           OR EXISTS(SELECT FROM confirmed_cuts WHERE instance_id=$2 AND item_id=$3 AND file_id=$4)
           OR NOT EXISTS(SELECT FROM edition_files WHERE edition_id=$5 AND retired)",
        )
        .bind(current)
        .bind(instance)
        .bind(item)
        .bind(file)
        .bind(edition)
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(Error::Conflict);
    }
    activate(&mut tx, edition, file).await?;
    sqlx::query(
        "INSERT INTO confirmed_cuts(library_id,instance_id,item_id,file_id,edition_id)
        VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(library)
    .bind(instance)
    .bind(item)
    .bind(file)
    .bind(edition)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE managed_sources SET edition_id=$3 WHERE instance_id=$1 AND item_id=$2")
        .bind(instance)
        .bind(item)
        .bind(edition)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE edition_files SET retired=true WHERE edition_id=$1 AND file_id=$2")
        .bind(current)
        .bind(file)
        .execute(&mut *tx)
        .await?;
    Ok(tx.commit().await?)
}
