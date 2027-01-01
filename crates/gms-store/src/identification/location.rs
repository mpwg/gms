// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bind sidecar evidence to the exact root and media file recorded by a scan.

use std::{os::unix::fs::MetadataExt, path::Path, time::UNIX_EPOCH};

use gms_arr::nfo::{Document, Kind};
use sqlx::PgConnection;
use uuid::Uuid;

use super::Error;
use crate::sidecars;

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(super) struct Location {
    pub library_id: Uuid,
    pub root_id: Uuid,
    pub root: String,
    pub relative_path: String,
    pub movie: bool,
    pub scan_generation: i64,
    root_device: i64,
    root_inode: i64,
    fs_device: i64,
    fs_inode: i64,
    modified_ns: i64,
    byte_length: i64,
}

#[derive(Debug)]
pub(super) struct Documents {
    pub file: Option<Document>,
    pub series: Option<Document>,
    pub issue: Option<sidecars::Error>,
}

pub(super) async fn load(db: &mut PgConnection, file: Uuid) -> Result<Location, Error> {
    sqlx::query_as(
        "SELECT f.library_id,f.root_id,r.path AS root,f.relative_path,l.kind='movies' AS movie,
                r.scan_generation,r.fs_device AS root_device,r.fs_inode AS root_inode,
                f.fs_device,f.fs_inode,f.modified_ns,f.byte_length
         FROM media_files f
         JOIN media_roots r ON r.id=f.root_id AND r.library_id=f.library_id
         JOIN libraries l ON l.id=f.library_id
         WHERE f.id=$1 AND f.available AND r.scan_generation>0
           AND r.fs_device IS NOT NULL AND f.fs_device IS NOT NULL",
    )
    .bind(file)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Invalid)
}

impl Location {
    fn check(&self, root: &Path, relative: &Path) -> Result<(), Error> {
        let key = gms_files::root_key(root).map_err(|_| Error::Stale)?;
        if key != (self.root_device as u64, self.root_inode as u64) {
            return Err(Error::Stale);
        }
        let media = gms_files::open(root, relative)
            .and_then(|file| file.metadata())
            .map_err(|_| Error::Stale)?;
        let modified = media
            .modified()
            .map_err(|_| Error::Stale)?
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Stale)?;
        if media.dev() as i64 != self.fs_device
            || media.ino() as i64 != self.fs_inode
            || i64::try_from(media.len()).ok() != Some(self.byte_length)
            || i64::try_from(modified.as_nanos()).ok() != Some(self.modified_ns)
        {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

fn series(root: &Path, relative: &Path) -> Result<Option<Document>, sidecars::Error> {
    let mut show = None;
    for folder in relative.ancestors().skip(1).take(2) {
        // A shared library root cannot supply a series identity.
        if folder.as_os_str().is_empty() {
            break;
        }
        if let Some(doc) = sidecars::read(root, &folder.join("tvshow.nfo"), Kind::TvShow)? {
            show = Some(match show {
                Some(nearer) => sidecars::merge(nearer, doc)?,
                None => doc,
            });
        }
    }
    Ok(show)
}

pub(super) async fn read(location: &Location) -> Result<Documents, Error> {
    let location = location.clone();
    tokio::task::spawn_blocking(move || {
        let root = Path::new(&location.root);
        let relative = Path::new(&location.relative_path);
        location.check(root, relative)?;
        let kind = if location.movie {
            Kind::Movie
        } else {
            Kind::Episode
        };
        let file = sidecars::read(root, relative, kind);
        let series = if location.movie {
            Ok(None)
        } else {
            series(root, relative)
        };
        location.check(root, relative)?;

        // Preserve valid evidence from the other scope for manual review.
        let issue = match (file.as_ref().err(), series.as_ref().err()) {
            (Some(sidecars::Error::Conflict), _) | (_, Some(sidecars::Error::Conflict)) => {
                Some(sidecars::Error::Conflict)
            }
            (a, b) => a.or(b).copied(),
        };
        Ok(Documents {
            file: file.ok().flatten(),
            series: series.ok().flatten(),
            issue,
        })
    })
    .await
    .map_err(|_| Error::Stale)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{catalog, scan};
    use gms_arr::nfo::Id;
    use sqlx::PgPool;
    use std::{fs, os::unix::fs::symlink};

    // Synthetic Matroska v4 audio with a single stereo Opus track.
    const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
        \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
        \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
        \xe1\x83\x9f\x81\x02";

    fn fixture(relative: &str, movie: bool) -> (tempfile::TempDir, Location) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("media");
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, MKV).unwrap();
        let folder = fs::metadata(&root).unwrap();
        let file = fs::metadata(path).unwrap();
        let location = Location {
            library_id: Uuid::new_v4(),
            root_id: Uuid::new_v4(),
            root: root.to_str().unwrap().to_owned(),
            relative_path: relative.into(),
            movie,
            scan_generation: 1,
            root_device: folder.dev() as i64,
            root_inode: folder.ino() as i64,
            fs_device: file.dev() as i64,
            fs_inode: file.ino() as i64,
            modified_ns: file
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos() as i64,
            byte_length: file.len() as i64,
        };
        (dir, location)
    }

    #[sqlx::test]
    #[ignore = "requires a disposable PostgreSQL cluster"]
    async fn only_available_files_with_complete_scan_identities_can_load(pool: PgPool) {
        let (_dir, mut expected) = fixture("Amber/Clip.mkv", true);
        let actor = sqlx::query_scalar("INSERT INTO users(username,role,enabled) VALUES ('Operator','admin',true) RETURNING id")
            .fetch_one(&pool).await.unwrap();
        expected.library_id = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES ('Test','movies') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let mut db = pool.acquire().await.unwrap();
        expected.root_id = catalog::register_root(&mut db, expected.library_id, &expected.root)
            .await
            .unwrap();
        scan::scan_root(&pool, actor, expected.root_id)
            .await
            .unwrap();
        let id = sqlx::query_scalar("SELECT id FROM media_files WHERE available")
            .fetch_one(&mut *db)
            .await
            .unwrap();
        assert_eq!(load(&mut db, id).await.unwrap(), expected);
        sqlx::query("UPDATE libraries SET kind='shows' WHERE id=$1")
            .bind(expected.library_id)
            .execute(&mut *db)
            .await
            .unwrap();
        assert!(!load(&mut db, id).await.unwrap().movie);
        let unknown = Uuid::new_v4();
        catalog::save_file(
            &mut db,
            expected.library_id,
            expected.root_id,
            unknown,
            "New.mkv",
        )
        .await
        .unwrap();
        assert_eq!(load(&mut db, unknown).await, Err(Error::Invalid));
        sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
            .bind(id)
            .execute(&mut *db)
            .await
            .unwrap();
        assert_eq!(load(&mut db, id).await, Err(Error::Invalid));
        sqlx::query("UPDATE media_files SET available=true WHERE id=$1")
            .bind(id)
            .execute(&mut *db)
            .await
            .unwrap();
        sqlx::query("UPDATE media_roots SET fs_device=NULL,fs_inode=NULL")
            .execute(&mut *db)
            .await
            .unwrap();
        assert_eq!(load(&mut db, id).await, Err(Error::Invalid));
    }

    #[tokio::test]
    async fn movies_use_movie_evidence_and_unreadable_sidecars_require_review() {
        let (_dir, location) = fixture("Amber/Clip.mkv", true);
        let folder = Path::new(&location.root).join("Amber");
        fs::write(
            folder.join("movie.nfo"),
            "<movie><tmdbid>8</tmdbid></movie>",
        )
        .unwrap();
        fs::write(
            folder.join("tvshow.nfo"),
            "<tvshow><tvdbid>12</tvdbid></tvshow>",
        )
        .unwrap();
        let docs = read(&location).await.unwrap();
        assert_eq!(docs.file.unwrap().ids, [Id::Tmdb(8)]);
        assert!(docs.series.is_none() && docs.issue.is_none());
        symlink("movie.nfo", folder.join("Clip.nfo")).unwrap();
        let docs = read(&location).await.unwrap();
        assert_eq!(docs.issue, Some(sidecars::Error::Unavailable));
        assert!(docs.file.is_none());
    }

    #[tokio::test]
    async fn episodes_keep_their_own_ids_and_combine_only_consistent_show_evidence() {
        let (_dir, location) = fixture("Wave/First/Pilot.mkv", false);
        let show = Path::new(&location.root).join("Wave");
        let episode = show.join("First/Pilot.nfo");
        let season = show.join("First/tvshow.nfo");
        fs::write(
            &episode,
            "<episodedetails><tvdbid>4</tvdbid></episodedetails>",
        )
        .unwrap();
        fs::write(
            show.join("tvshow.nfo"),
            "<tvshow><tvdbid>3</tvdbid></tvshow>",
        )
        .unwrap();
        fs::write(&season, "<tvshow><year>2025</year></tvshow>").unwrap();
        let docs = read(&location).await.unwrap();
        assert!(docs.issue.is_none());
        assert_eq!(docs.file.unwrap().ids, [Id::Tvdb(4)]);
        let series = docs.series.unwrap();
        assert_eq!(series.ids, [Id::Tvdb(3)]);
        assert_eq!(series.year, Some(2025));
        fs::write(&season, "<tvshow><tvdbid>9</tvdbid></tvshow>").unwrap();
        let docs = read(&location).await.unwrap();
        assert_eq!(docs.issue, Some(sidecars::Error::Conflict));
        assert!(docs.series.is_none());
        assert_eq!(docs.file.unwrap().ids, [Id::Tvdb(4)]);
        fs::remove_file(season).unwrap();
        fs::write(episode, "<broken>").unwrap();
        let docs = read(&location).await.unwrap();
        assert_eq!(docs.issue, Some(sidecars::Error::InvalidDocument));
        assert_eq!(docs.series.unwrap().ids, [Id::Tvdb(3)]);
    }

    #[tokio::test]
    async fn series_metadata_must_not_come_from_the_library_root() {
        let (_dir, location) = fixture("Wave/Pilot.mkv", false);
        let root = Path::new(&location.root);
        fs::write(
            root.join("tvshow.nfo"),
            "<tvshow><tvdbid>9</tvdbid></tvshow>",
        )
        .unwrap();
        fs::write(
            root.join("Wave/tvshow.nfo"),
            "<tvshow><tvdbid>3</tvdbid></tvshow>",
        )
        .unwrap();
        let docs = read(&location).await.unwrap();
        assert!(docs.file.is_none() && docs.issue.is_none());
        assert_eq!(docs.series.unwrap().ids, [Id::Tvdb(3)]);
    }

    #[tokio::test]
    async fn missing_media_or_any_stale_file_attribute_invalidates_evidence() {
        let (_dir, location) = fixture("Clip.mkv", true);
        for stale in [
            Location {
                fs_device: location.fs_device ^ 1,
                ..location.clone()
            },
            Location {
                fs_inode: location.fs_inode ^ 1,
                ..location.clone()
            },
            Location {
                modified_ns: location.modified_ns ^ 1,
                ..location.clone()
            },
            Location {
                byte_length: location.byte_length + 1,
                ..location.clone()
            },
        ] {
            assert!(matches!(read(&stale).await, Err(Error::Stale)));
        }
        let media = Path::new(&location.root).join("Clip.mkv");
        fs::rename(&media, media.with_file_name("Moved.mkv")).unwrap();
        assert!(matches!(read(&location).await, Err(Error::Stale)));
        symlink("Moved.mkv", media).unwrap();
        assert!(matches!(read(&location).await, Err(Error::Stale)));
    }

    #[tokio::test]
    async fn a_replaced_root_is_stale_even_if_the_file_is_unchanged() {
        let (_dir, location) = fixture("Clip.mkv", true);
        let root = Path::new(&location.root);
        let old = root.with_file_name("previous");
        fs::rename(root, &old).unwrap();
        fs::create_dir(root).unwrap();
        fs::hard_link(old.join("Clip.mkv"), root.join("Clip.mkv")).unwrap();
        assert!(matches!(read(&location).await, Err(Error::Stale)));
    }
}
