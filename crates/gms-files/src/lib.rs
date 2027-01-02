// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only access to configured media roots on Unix.
//!
//! Supply an absolute physical root path without symbolic links, including
//! its ancestors. Each lookup opens a single component relative to an open
//! directory. Replacing a name with a symlink cannot redirect a later lookup.

use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use gms_media::{Chapter, Inspection, SeekPoint, Track, mkv, mp4};
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags};

pub mod fonts;
pub mod subtitles;

#[cfg(test)]
mod tests;

const MAX_ENTRIES: usize = 1_000_000;
const MAX_RETAINED_BYTES: usize = 512 * 1024 * 1024;

/// Both lists are sorted by path relative to the configured root.
#[derive(Debug, PartialEq, Eq)]
pub struct ScanReport {
    pub sources: Vec<Source>,
    pub rejected: Vec<Rejected>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Rejected {
    pub relative: PathBuf,
    pub reason: Rejection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// Invalid or truncated metadata, including a per-file parser limit.
    InvalidContainer,
    /// A link encountered below the root. Its target was not inspected.
    SymbolicLink,
}

/// Metadata read from the same file descriptor as the container.
#[derive(Debug, PartialEq, Eq)]
pub struct Source {
    /// Path within the configured root at scan time.
    pub relative: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub bytes: u64,
    pub modified: SystemTime,
    pub inspection: Inspection,
}

impl Source {
    // Include allocated seek tables and strings even for tiny media files.
    fn allocated_bytes(&self) -> usize {
        let inspection = &self.inspection;
        let text: usize = inspection
            .tracks
            .iter()
            .flat_map(|t| [&t.name, &t.language, &t.codec, &t.profile])
            .chain(inspection.chapters.iter().map(|chapter| &chapter.title))
            .flatten()
            .map(String::capacity)
            .sum();
        self.relative.capacity()
            + inspection.tracks.capacity() * size_of::<Track>()
            + inspection.chapters.capacity() * size_of::<Chapter>()
            + inspection.seek_points.capacity() * size_of::<SeekPoint>()
            + text
    }
}

fn limit_exceeded() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "media scan limit exceeded")
}

fn invalid_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid media path")
}

// O_NONBLOCK prevents waiting on a FIFO swapped in for a regular file.
fn child(parent: impl AsFd, name: &OsStr, flags: OFlags) -> io::Result<OwnedFd> {
    let flags = flags | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(fs::openat(parent, name, flags, Mode::empty())?)
}

fn descend(mut directory: OwnedFd, path: &Path) -> io::Result<OwnedFd> {
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err(invalid_path());
        };
        directory = child(&directory, name, OFlags::DIRECTORY)?;
    }
    Ok(directory)
}

fn root_directory(root: &Path) -> io::Result<OwnedFd> {
    let path = root.strip_prefix("/").map_err(|_| invalid_path())?;
    let start = child(fs::CWD, OsStr::new("/"), OFlags::DIRECTORY)?;
    descend(start, path)
}

/// Identify the opened directory so a missing mount cannot look like an empty library.
pub fn root_key(root: &Path) -> io::Result<(u64, u64)> {
    let metadata = File::from(root_directory(root)?).metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

fn regular_file(parent: impl AsFd, name: &OsStr) -> io::Result<(File, Metadata)> {
    let file = File::from(child(parent, name, OFlags::empty())?);
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid_path());
    }
    Ok((file, metadata))
}

/// Open a regular file read-only beneath an absolute, symlink-free root.
///
/// # Errors
///
/// Rejects absolute or parent-relative file names, symlinks and special
/// files. I/O errors propagate. Callers requiring a particular version must
/// compare the returned file's metadata with the original [`Source`].
pub fn open(root: &Path, relative: &Path) -> io::Result<File> {
    let name = relative.file_name().ok_or_else(invalid_path)?;
    let parent = relative.parent().ok_or_else(invalid_path)?;
    let directory = descend(root_directory(root)?, parent)?;
    let (file, _) = regular_file(directory, name)?;
    Ok(file)
}

/// Inspect MP4 and MKV files under an absolute, symlink-free root.
///
/// Symbolic links and special files are ignored. Scan results are sorted
/// independently of directory enumeration order.
///
/// # Errors
///
/// Any traversal or inspection failure aborts the scan. Limits are 64
/// subdirectories deep, 1,000,000 entries, 16 MiB of metadata reads per
/// file and 512 MiB of retained result buffers per scan.
pub fn scan(root: &Path) -> io::Result<Vec<Source>> {
    scan_with_limits(root, MAX_ENTRIES, MAX_RETAINED_BYTES)
}

/// Like [`scan`], but report links and unreadable container formats separately.
/// A parser's per-file limits, including the 16 MiB metadata budget, count
/// as [`Rejection::InvalidContainer`]. Other special files are ignored.
///
/// # Errors
///
/// Traversal and I/O failures still abort the scan. Both lists share the
/// scan's entry and memory limits. Exceeding either limit or the directory
/// depth limit aborts the scan.
pub fn scan_report(root: &Path) -> io::Result<ScanReport> {
    Scan::run(root, ScanMode::Report, MAX_ENTRIES, MAX_RETAINED_BYTES)
}

fn scan_with_limits(
    root: &Path,
    entries_left: usize,
    bytes_left: usize,
) -> io::Result<Vec<Source>> {
    Ok(Scan::run(root, ScanMode::Strict, entries_left, bytes_left)?.sources)
}

#[derive(PartialEq, Eq)]
enum ScanMode {
    Strict,
    Report,
}

struct Scan {
    mode: ScanMode,
    entries_left: usize,
    bytes_left: usize,
    sources: Vec<Source>,
    rejected: Vec<Rejected>,
}

impl Scan {
    fn run(
        root: &Path,
        mode: ScanMode,
        entries_left: usize,
        bytes_left: usize,
    ) -> io::Result<ScanReport> {
        let mut scan = Self {
            mode,
            entries_left,
            bytes_left,
            sources: Vec::new(),
            rejected: Vec::new(),
        };
        scan.visit(root_directory(root)?, Path::new(""), 64)?;
        scan.sources
            .sort_unstable_by(|a, b| a.relative.cmp(&b.relative));
        scan.rejected
            .sort_unstable_by(|a, b| a.relative.cmp(&b.relative));
        Ok(ScanReport {
            sources: scan.sources,
            rejected: scan.rejected,
        })
    }

    fn account_for_entry(&mut self, allocated: usize) -> io::Result<()> {
        self.bytes_left = self
            .bytes_left
            .checked_sub(allocated)
            .ok_or_else(limit_exceeded)?;
        let buffers = self.sources.capacity() * size_of::<Source>()
            + self.rejected.capacity() * size_of::<Rejected>();
        if buffers > self.bytes_left {
            return Err(limit_exceeded());
        }
        Ok(())
    }

    fn reject(&mut self, relative: PathBuf, reason: Rejection) -> io::Result<()> {
        let allocated = relative.capacity();
        self.rejected.push(Rejected { relative, reason });
        self.account_for_entry(allocated)
    }

    fn visit(&mut self, directory: OwnedFd, path: &Path, depth_left: usize) -> io::Result<()> {
        let mut dir = Dir::new(directory)?;
        while let Some(entry) = dir.read() {
            let entry = entry?;
            let bytes = entry.file_name().to_bytes();
            if matches!(bytes, b"." | b"..") {
                continue;
            }
            self.entries_left = self
                .entries_left
                .checked_sub(1)
                .ok_or_else(limit_exceeded)?;
            let name = OsStr::from_bytes(bytes);
            let parent = dir.fd()?;
            let kind = match entry.file_type() {
                FileType::Unknown => FileType::from_raw_mode(
                    fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode,
                ),
                kind => kind,
            };
            match kind {
                FileType::Directory => {
                    let depth = depth_left.checked_sub(1).ok_or_else(limit_exceeded)?;
                    let child = child(parent, name, OFlags::DIRECTORY)?;
                    self.visit(child, &path.join(name), depth)?;
                }
                FileType::RegularFile => self.inspect_file(parent, path, name)?,
                FileType::Symlink if self.mode == ScanMode::Report => {
                    self.reject(path.join(name), Rejection::SymbolicLink)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn inspect_file(&mut self, parent: impl AsFd, path: &Path, name: &OsStr) -> io::Result<()> {
        let Some(extension) = Path::new(name).extension() else {
            return Ok(());
        };
        let inspect = if extension.eq_ignore_ascii_case("mp4") {
            mp4::inspect::<File>
        } else if extension.eq_ignore_ascii_case("mkv") {
            mkv::inspect::<File>
        } else {
            return Ok(());
        };
        let (mut file, metadata) = regular_file(parent, name)?;
        let modified = metadata.modified()?;
        let inspection = match inspect(&mut file, 16 * 1024 * 1024) {
            Ok(inspection) => inspection,
            Err(error)
                if self.mode == ScanMode::Report
                    && matches!(
                        error.kind(),
                        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                    ) =>
            {
                return self.reject(path.join(name), Rejection::InvalidContainer);
            }
            Err(error) => return Err(error),
        };
        let source = Source {
            relative: path.join(name),
            device: metadata.dev(),
            inode: metadata.ino(),
            bytes: metadata.len(),
            modified,
            inspection,
        };
        let allocated = source.allocated_bytes();
        self.sources.push(source);
        self.account_for_entry(allocated)
    }
}
