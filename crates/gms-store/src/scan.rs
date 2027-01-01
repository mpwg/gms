// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reconcile a complete, read-only snapshot of one media root.
//! Never infer a title or a cut from a filename.

use std::{collections::HashMap, path::Path, time::UNIX_EPOCH};

use gms_files::{Rejection, ScanReport, Source};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    accounts::{self, AccountError},
    catalog::{self, Track, TrackKind},
};

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("administrator access required")]
    Permission(#[from] AccountError),
    #[error("media scan could not complete")]
    Read(#[from] std::io::Error),
    #[error("a newer scan or a different media root was detected")]
    Stale,
    #[error("invalid media metadata or relative path")]
    Invalid,
    #[error("could not update the media catalog")]
    Database(#[from] sqlx::Error),
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, sqlx::FromRow)]
struct Stamp {
    fs_device: i64,
    fs_inode: i64,
    byte_length: i64,
    modified_ns: i64,
}

#[derive(sqlx::FromRow)]
struct ScannedFile {
    id: Uuid,
    relative_path: String,
    #[sqlx(flatten)]
    stamp: Stamp,
}

impl Stamp {
    fn from_source(file: &Source) -> Result<Self, ScanError> {
        let modified = file
            .modified
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ScanError::Invalid)?;
        Ok(Self {
            // Device and inode are opaque 64-bit keys. Preserve their bit patterns.
            fs_device: file.device as i64,
            fs_inode: file.inode as i64,
            byte_length: i64::try_from(file.bytes).map_err(|_| ScanError::Invalid)?,
            modified_ns: i64::try_from(modified.as_nanos()).map_err(|_| ScanError::Invalid)?,
        })
    }
}

/// A completed scan publishes all changes or none. A path change with a
/// unique, unchanged file identity retains existing links. Ambiguous changes
/// produce new sources requiring review, with old associations left intact.
pub async fn scan_root(pool: &PgPool, actor: Uuid, root: Uuid) -> Result<(), ScanError> {
    accounts::require_admin(pool, actor).await?;
    let prepared = prepare(pool, root).await?;
    let mut tx = accounts::admin_transaction(pool, actor).await?;
    prepared.publish(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Root {
    id: Uuid,
    library_id: Uuid,
    path: String,
    scan_generation: i64,
}

pub(crate) struct Prepared {
    location: Root,
    key: (u64, u64),
    report: ScanReport,
}

pub(crate) async fn prepare(pool: &PgPool, root: Uuid) -> Result<Prepared, ScanError> {
    let location: Root =
        sqlx::query_as("SELECT id,library_id,path,scan_generation FROM media_roots WHERE id=$1")
            .bind(root)
            .fetch_one(pool)
            .await?;
    // No locks or database connections are held while reading the media tree.
    let directory = std::path::PathBuf::from(&location.path);
    let (key, report) = tokio::task::spawn_blocking(move || snapshot(&directory))
        .await
        .map_err(|_| ScanError::Stale)??;
    Ok(Prepared {
        location,
        key,
        report,
    })
}

impl Prepared {
    pub(crate) async fn publish(self, db: &mut PgConnection) -> Result<(), ScanError> {
        let Self {
            location,
            key,
            report,
        } = self;
        let Root {
            id: root,
            library_id: library,
            path,
            scan_generation: generation,
        } = location;
        let changed = sqlx::query(
            "UPDATE media_roots SET scan_generation=scan_generation+1,fs_device=$5,fs_inode=$6
         WHERE id=$1 AND library_id=$2 AND path=$3 AND scan_generation=$4 AND
         (fs_device IS NULL OR (fs_device=$5 AND fs_inode=$6))",
        )
        .bind(root)
        .bind(library)
        .bind(path)
        .bind(generation)
        .bind(key.0 as i64)
        .bind(key.1 as i64)
        .execute(&mut *db)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(ScanError::Stale);
        }
        if !report.rejected.is_empty() {
            let (mut containers, mut links) = (0i64, 0i64);
            for rejection in report.rejected {
                match rejection.reason {
                    Rejection::InvalidContainer => containers += 1,
                    Rejection::SymbolicLink => links += 1,
                }
            }
            sqlx::query("INSERT INTO scan_incidents(root_id,generation,rejected_containers,symbolic_links)
            VALUES ($1,$2,$3,$4)
            ON CONFLICT (root_id) DO UPDATE SET generation=EXCLUDED.generation,
                 rejected_containers=EXCLUDED.rejected_containers, symbolic_links=EXCLUDED.symbolic_links,
                 recorded_at=EXCLUDED.recorded_at")
            .bind(root).bind(generation+1).bind(containers).bind(links).execute(&mut *db).await?;
        }
        reconcile(db, root, library, report.sources).await
    }
}

fn snapshot(path: &Path) -> Result<((u64, u64), ScanReport), ScanError> {
    let key = gms_files::root_key(path)?;
    let report = gms_files::scan_report(path)?;
    if gms_files::root_key(path)? != key {
        return Err(ScanError::Stale);
    }
    Ok((key, report))
}

async fn reconcile(
    db: &mut PgConnection,
    root: Uuid,
    library: Uuid,
    sources: Vec<Source>,
) -> Result<(), ScanError> {
    let old: Vec<ScannedFile> = sqlx::query_as(
        "SELECT id,relative_path,fs_device,fs_inode,byte_length,modified_ns
         FROM media_files WHERE root_id=$1 AND fs_device IS NOT NULL",
    )
    .bind(root)
    .fetch_all(&mut *db)
    .await?;
    let mut known: HashMap<Stamp, HashMap<String, Uuid>> = HashMap::new();
    for file in old {
        known
            .entry(file.stamp)
            .or_default()
            .insert(file.relative_path, file.id);
    }
    let mut counts = HashMap::new();
    for source in &sources {
        *counts.entry(Stamp::from_source(source)?).or_insert(0usize) += 1;
    }
    // Free paths in the transaction before processing moves, including swaps.
    sqlx::query("UPDATE media_files SET available=false WHERE root_id=$1 AND available")
        .bind(root)
        .execute(&mut *db)
        .await?;
    for file in sources {
        let stamp = Stamp::from_source(&file)?;
        let path = file.relative.to_str().ok_or(ScanError::Invalid)?;
        let id = known
            .get(&stamp)
            .and_then(|candidates| {
                if counts[&stamp] == 1 && candidates.len() == 1 {
                    candidates.values().next()
                } else {
                    candidates.get(path)
                }
            })
            .copied()
            .unwrap_or_else(Uuid::new_v4);
        catalog::save_file(db, library, root, id, path).await?;
        let duration = file
            .inspection
            .duration
            .map(|v| i64::try_from(v.as_nanos()))
            .transpose()
            .map_err(|_| ScanError::Invalid)?;
        sqlx::query(
            "UPDATE media_files SET fs_device=$2,fs_inode=$3,byte_length=$4,
                     modified_ns=$5,duration_ns=$6 WHERE id=$1",
        )
        .bind(id)
        .bind(stamp.fs_device)
        .bind(stamp.fs_inode)
        .bind(stamp.byte_length)
        .bind(stamp.modified_ns)
        .bind(duration)
        .execute(&mut *db)
        .await?;
        save_tracks(db, id, &file.inspection.tracks).await?;
    }
    Ok(())
}

async fn save_tracks(
    db: &mut PgConnection,
    file: Uuid,
    tracks: &[gms_media::Track],
) -> Result<(), ScanError> {
    let mut numbers = Vec::with_capacity(tracks.len());
    for input in tracks {
        let number = i64::try_from(input.number).map_err(|_| ScanError::Invalid)?;
        numbers.push(number);
        let kind = match input.kind {
            gms_media::Kind::Video => TrackKind::Video,
            gms_media::Kind::Audio => TrackKind::Audio,
            gms_media::Kind::Subtitle => TrackKind::Subtitle,
            gms_media::Kind::Other => TrackKind::Other,
        };
        let track = Track {
            number,
            kind,
            codec: input.codec.as_deref(),
            profile: input.profile.as_deref(),
            language: input.language.as_deref(),
            name: input.name.as_deref(),
            enabled: input.enabled,
            original: input.original,
            is_default: input.default,
            forced: input.forced,
            width: input.video.as_ref().and_then(|v| v.width).map(i64::from),
            height: input.video.as_ref().and_then(|v| v.height).map(i64::from),
            audio: input.audio.as_ref(),
        };
        catalog::save_track(db, file, &track).await?;
    }
    sqlx::query("DELETE FROM tracks WHERE file_id=$1 AND NOT(number=ANY($2))")
        .bind(file)
        .bind(&numbers)
        .execute(&mut *db)
        .await?;
    Ok(())
}
