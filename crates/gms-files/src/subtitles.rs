// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only subtitle access through a verified handle or a sibling file.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io::{self, Read, Seek},
    path::Path,
};

pub use gms_media::mkv::attachments;
use gms_media::subtitle::sidecar;
pub use gms_media::subtitle::{Format, Sidecar, language, webvtt};
use gms_media::{mkv, mp4};
use rustix::fs::{self, AtFlags, Dir, FileType};

use crate::{descend, invalid_path, limit_exceeded, regular_file, root_directory};

const MAX_ENTRIES: usize = 16_384;
const MAX_TRACKS: usize = 64;
const MAX_TEXT: u64 = 8 * 1024 * 1024;
const MAX_PGS: u64 = 64 * 1024 * 1024;
const MAX_LIST_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Copy)]
pub enum Container {
    Matroska,
    Mp4,
}

impl Container {
    /// Check the container layout once, without reading sample payloads.
    pub fn exportable(self, file: &mut (impl Read + Seek)) -> io::Result<Vec<(u64, Format)>> {
        match self {
            Self::Matroska => mkv::subtitles::exportable(file),
            Self::Mp4 => mp4::subtitles::exportable(file),
        }
    }

    pub fn extract(
        self,
        file: &mut (impl Read + Seek),
        number: u64,
        format: Format,
    ) -> io::Result<Vec<u8>> {
        match self {
            Self::Matroska => mkv::subtitles::extract(file, number, format),
            Self::Mp4 => mp4::subtitles::extract(file, number, format),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct External {
    pub name: String,
    pub track: Sidecar,
}

/// Return readable, unambiguous tracks in basename order. Skip malformed,
/// empty and oversized files. Abort rather than return a partial directory
/// above 16,384 entries, 64 candidates or 128 MiB of subtitle reads.
pub fn list(root: &Path, media: &Path) -> io::Result<Vec<External>> {
    let (dir, tracks) = discover(root, media)?;
    let mut budget = MAX_LIST_BYTES;
    let mut valid = Vec::new();
    for track in tracks {
        if contents(&dir, &track, &mut budget)?.is_some() {
            valid.push(track);
        }
    }
    Ok(valid)
}

/// Recheck ownership by exact basename for every request. Return the original
/// bytes, including any UTF-8 BOM. Text is limited to 8 MiB and SUP to 64 MiB.
pub fn read(root: &Path, media: &Path, name: &str) -> io::Result<Vec<u8>> {
    let (dir, tracks) = discover(root, media)?;
    let track = tracks
        .iter()
        .find(|t| t.name == name)
        .ok_or(io::ErrorKind::NotFound)?;
    let mut budget = MAX_LIST_BYTES;
    contents(&dir, track, &mut budget)?.ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// Read a candidate from the same directory identified at configuration
/// time. Open the mount once so replacing it cannot redirect a request.
pub fn archived(root: &Path, key: (u64, u64), relative: &Path) -> io::Result<Option<Vec<u8>>> {
    use std::{fs::File, os::unix::fs::MetadataExt};
    let dir = File::from(root_directory(root)?);
    let meta = dir.metadata()?;
    if (meta.dev(), meta.ino()) != key {
        return Err(invalid_path());
    }
    let name = relative.file_name().ok_or_else(invalid_path)?;
    let parent = relative.parent().ok_or_else(invalid_path)?;
    let opened = descend(dir.into(), parent).and_then(|fd| regular_file(fd, name));
    let (file, meta) = match opened {
        Ok(opened) => opened,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::NotADirectory
            ) || e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    if meta.nlink() != 1 || meta.len() > MAX_TEXT {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    (&file).take(MAX_TEXT + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    if bytes.len() as u64 != meta.len()
        || after.nlink() != 1
        || after.len() != meta.len()
        || after.modified()? != meta.modified()?
    {
        return Err(invalid_path());
    }
    Ok(Some(bytes))
}

fn video_stem(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    (ext.eq_ignore_ascii_case("mp4") || ext.eq_ignore_ascii_case("mkv")).then_some(stem)
}

fn discover(root: &Path, media: &Path) -> io::Result<(Dir, Vec<External>)> {
    if media.as_os_str().len() > 4096 || root.as_os_str().len() > 4096 {
        return Err(invalid_path());
    }
    let path = media.to_str().ok_or_else(invalid_path)?;
    if matches!(path.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', ..])
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path.split('/').any(|p| matches!(p, "" | "." | ".."))
        || media.components().count() > 65
    {
        return Err(invalid_path());
    }
    let video = media
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(invalid_path)?;
    if video_stem(video).is_none_or(|s| s.trim().is_empty()) {
        return Err(invalid_path());
    }
    let parent = media.parent().ok_or_else(invalid_path)?;
    let mut dir = Dir::new(descend(root_directory(root)?, parent)?)?;
    let mut others = BTreeMap::new();
    let mut found = false;
    let mut tracks = Vec::new();
    let mut left = MAX_ENTRIES;
    while let Some(entry) = dir.read() {
        let entry = entry?;
        let bytes = entry.file_name().to_bytes();
        if matches!(bytes, b"." | b"..") {
            continue;
        }
        left = left.checked_sub(1).ok_or_else(limit_exceeded)?;
        let Ok(name) = str::from_utf8(bytes) else {
            continue;
        };
        let kind = match entry.file_type() {
            FileType::Unknown => FileType::from_raw_mode(
                fs::statat(dir.fd()?, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode,
            ),
            kind => kind,
        };
        if kind != FileType::RegularFile {
            continue;
        }
        if name == video {
            found = true;
        } else if let Some(stem) = video_stem(name) {
            others.insert(stem.to_owned(), name.to_owned());
        } else if let Some(track) = sidecar(video, name) {
            if tracks.len() == MAX_TRACKS {
                return Err(limit_exceeded());
            }
            tracks.push(External {
                name: name.to_owned(),
                track,
            });
        }
    }
    if !found || regular_file(dir.fd()?, OsStr::new(video))?.1.len() == 0 {
        return Err(invalid_path());
    }
    // A dotted stem can itself end with a language or flag. Check every
    // possible boundary, including the identical stem of another container.
    tracks.retain(|t| {
        !t.name.match_indices('.').any(|(i, _)| {
            others
                .get(&t.name[..i])
                .is_some_and(|other| sidecar(other, &t.name).is_some())
        })
    });
    tracks.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok((dir, tracks))
}

fn contents(dir: &Dir, track: &External, budget: &mut u64) -> io::Result<Option<Vec<u8>>> {
    let (mut file, meta) = match regular_file(dir.fd()?, OsStr::new(&track.name)) {
        Ok(opened) => opened,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let limit = if track.track.format == Format::Pgs {
        MAX_PGS
    } else {
        MAX_TEXT
    };
    if !(1..=limit).contains(&meta.len()) {
        return Ok(None);
    }
    *budget = budget.checked_sub(meta.len()).ok_or_else(limit_exceeded)?;
    let mut bytes = vec![0; meta.len() as usize];
    file.read_exact(&mut bytes)?;
    let after = file.metadata()?;
    if after.len() != meta.len() || after.modified()? != meta.modified()? {
        return Ok(None);
    }
    let valid = match track.track.format {
        Format::Pgs => framed(&bytes),
        _ => str::from_utf8(&bytes).is_ok_and(|text| {
            !text.contains('\0')
                && !text
                    .strip_prefix('\u{feff}')
                    .unwrap_or(text)
                    .trim()
                    .is_empty()
        }),
    };
    Ok(valid.then_some(bytes))
}

// SUP segment headers contain PG, two timestamps, a type and the big-endian
// payload length. Check framing only, without decoding the bitmap.
fn framed(mut data: &[u8]) -> bool {
    for _ in 0..262_144 {
        let Some((header, payload)) = data.split_at_checked(13) else {
            return false;
        };
        let size = usize::from(u16::from_be_bytes([header[11], header[12]]));
        if !header.starts_with(b"PG")
            || !matches!((header[10], size), (0x14..=0x17, 1..) | (0x80, 0))
        {
            return false;
        }
        let Some(rest) = payload.get(size..) else {
            return false;
        };
        if rest.is_empty() {
            return true;
        }
        data = rest;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    // SUP framing. Empty 1920x1080 presentation composition followed by END.
    // https://blog.thescorpius.com/index.php/2017/07/15/presentation-graphic-stream-sup-files-bluray-subtitle-format/
    const SUP: &[u8] = &[
        0x50, 0x47, 0, 0, 0, 0, 0, 0, 0, 0, 0x16, 0, 11, 0x07, 0x80, 0x04, 0x38, 0x10, 0, 0, 0x80,
        0, 0, 0, 0x50, 0x47, 0, 0, 0, 0, 0, 0, 0, 0, 0x80, 0, 0,
    ];

    #[test]
    fn each_read_observes_same_size_edits_and_removal() -> io::Result<()> {
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        let media = Path::new("Movies/Amber.mkv");
        let name = "Amber.en.forced.srt";
        fs::create_dir(root.join("Movies"))?;
        fs::write(root.join(media), b"video")?;
        let path = root.join("Movies").join(name);
        let initial = "\u{feff}1\n00:00:00,000 --> 00:00:01,000\nBlue\n";
        fs::write(&path, initial)?;
        assert_eq!(
            list(&root, media)?,
            [External {
                name: name.into(),
                track: Sidecar {
                    format: Format::Srt,
                    language: Some("en".into()),
                    forced: true,
                    default: false,
                    hearing_impaired: false,
                },
            }]
        );
        assert_eq!(read(&root, media, name)?, initial.as_bytes());
        let updated = initial.replace("Blue", "Gold");
        fs::write(&path, &updated)?;
        assert_eq!(read(&root, media, name)?, updated.as_bytes());
        fs::remove_file(path)?;
        assert!(read(&root, media, name).is_err());
        assert!(list(&root, media)?.is_empty());
        Ok(())
    }

    #[test]
    fn only_valid_tracks_in_the_same_directory_are_listed_in_name_order() -> io::Result<()> {
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        let media = Path::new("Film.MP4");
        fs::write(root.join(media), b"video")?;
        let valid = [
            (
                "Film.de.ass",
                Format::Ass,
                b"[Script Info]\nScriptType: v4.00+\n\n[Events]\n".as_slice(),
            ),
            (
                "Film.en.vtt",
                Format::WebVtt,
                b"WEBVTT\n\n00:00.000 --> 00:01.000\nTest\n",
            ),
            ("Film.fr.SUP", Format::Pgs, SUP),
            (
                "Film.srt",
                Format::Srt,
                "1\n00:00:00,000 --> 00:00:01,000\n茶\n".as_bytes(),
            ),
        ];
        for (name, _, data) in valid.iter().rev() {
            fs::write(root.join(name), data)?;
        }
        fs::create_dir(root.join("Other"))?;
        fs::write(root.join("Other/Film.en.srt"), b"Another title")?;
        let mut malformed = SUP.to_vec();
        malformed[24] = 0;
        let mut unknown = SUP.to_vec();
        unknown[10] = 0xff;
        for (name, data) in [
            ("Film.it.ass", b"".as_slice()),
            ("Film.es.srt", b"\xef\xbb\xbf \n"),
            ("Film.cc.srt", b"\xff\xfe"),
            ("Film.default.vtt", b"abc\0def"),
            ("Film.en.sup", &SUP[..12]),
            ("Film.de.sup", &SUP[..SUP.len() - 1]),
            ("Film.ko.sup", &malformed),
            ("Film.ja.sup", &unknown),
            ("Film 2.srt", b"Different movie"),
            ("Film - Cut.srt", b"Other cut"),
        ] {
            fs::write(root.join(name), data)?;
            assert!(read(&root, media, name).is_err(), "{name}");
        }
        for (name, length) in [
            ("Film.cc.vtt", 8 * 1024 * 1024 + 1),
            ("Film.cc.sup", 64 * 1024 * 1024 + 1),
        ] {
            fs::File::create(root.join(name))?.set_len(length)?;
            assert!(read(&root, media, name).is_err(), "{name}");
        }
        let tracks = list(&root, media)?;
        assert_eq!(tracks.len(), valid.len());
        for (track, (name, format, bytes)) in tracks.iter().zip(valid) {
            assert_eq!(track.name, name);
            assert_eq!(track.track.format, format);
            assert_eq!(read(&root, media, name)?, bytes);
        }
        Ok(())
    }

    #[test]
    fn a_new_competing_stem_or_second_container_revokes_the_previous_match() -> io::Result<()> {
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        let media = Path::new("Film.mkv");
        let variant = Path::new("Film.en.mp4");
        let name = "Film.en.forced.srt";
        fs::write(root.join(media), b"video")?;
        fs::write(root.join(name), b"words")?;
        assert_eq!(read(&root, media, name)?, b"words");
        fs::write(root.join(variant), b"version")?;
        for file in [media, variant] {
            assert!(read(&root, file, name).is_err());
            assert!(list(&root, file)?.is_empty());
        }
        fs::remove_file(root.join(variant))?;
        fs::write(root.join("Film.MP4"), b"other")?;
        assert!(read(&root, media, name).is_err());
        fs::remove_file(root.join("Film.MP4"))?;
        fs::write(root.join("Film 2.mp4"), b"unrelated")?;
        assert_eq!(read(&root, media, name)?, b"words");
        fs::remove_file(root.join(media))?;
        assert!(read(&root, media, name).is_err());
        assert!(list(&root, media).is_err());
        Ok(())
    }

    #[test]
    fn traversal_symlinks_and_special_files_are_never_followed() -> io::Result<()> {
        use rustix::fs::{CWD, Mode, mkfifoat};
        let dir = tempdir()?;
        let base = dir.path().canonicalize()?;
        let root = base.join("library");
        let media = Path::new("Films/A.mkv");
        let name = "A.en.srt";
        let subs = root.join("Films").join(name);
        fs::create_dir_all(root.join("Films"))?;
        fs::write(root.join(media), b"video")?;
        fs::write(&subs, b"track")?;
        assert_eq!(list(&root, media)?.len(), 1);
        for invalid in [
            "./Films/A.mkv",
            "Films//A.mkv",
            "Films/./A.mkv",
            "Films/A.mkv/",
            "Films/../Films/A.mkv",
            "/Films/A.mkv",
            r"Films\A.mkv",
        ] {
            assert!(list(&root, Path::new(invalid)).is_err(), "{invalid}");
        }
        assert!(list(&root, &root.join(media)).is_err());
        for invalid in [
            "",
            "./A.en.srt",
            "../Films/A.en.srt",
            "Films/A.en.srt",
            r"..\A.en.srt",
            "a.en.srt",
        ] {
            assert!(read(&root, media, invalid).is_err(), "{invalid}");
        }
        assert!(read(&root, media, subs.to_str().unwrap()).is_err());
        fs::write(base.join("outside"), b"must not be read")?;
        fs::remove_file(&subs)?;
        symlink(base.join("outside"), &subs)?;
        mkfifoat(CWD, root.join("Films/A.srt"), Mode::RUSR | Mode::WUSR)?;
        fs::create_dir(root.join("Films/A.de.srt"))?;
        for invalid in [name, "A.srt", "A.de.srt"] {
            assert!(read(&root, media, invalid).is_err(), "{invalid}");
        }
        assert!(list(&root, media)?.is_empty());
        fs::remove_file(&subs)?;
        fs::write(&subs, b"track")?;
        symlink(&root, base.join("link"))?;
        symlink("Films", root.join("alias"))?;
        assert!(read(&base.join("link"), media, name).is_err());
        assert!(read(&root, Path::new("alias/A.mkv"), name).is_err());
        fs::remove_file(root.join(media))?;
        symlink(base.join("outside"), root.join(media))?;
        assert!(read(&root, media, name).is_err());
        Ok(())
    }

    #[test]
    fn a_drive_relative_path_is_rejected_even_when_it_names_a_local_file() -> io::Result<()> {
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        let media = Path::new("C:Film.mkv");
        fs::write(root.join(media), b"video")?;
        fs::write(root.join("C:Film.en.srt"), b"track")?;
        assert!(list(&root, media).is_err());
        assert!(read(&root, media, "C:Film.en.srt").is_err());
        Ok(())
    }

    #[test]
    fn too_many_candidates_abort_the_lookup_instead_of_truncating_it() -> io::Result<()> {
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        let media = Path::new("A.mkv");
        fs::write(root.join(media), b"video")?;
        for language in ["de", "fr", "it", "en", "ja", "es", "ko", "zh"] {
            for flag in ["", ".forced", ".cc"] {
                for format in ["ass", "srt", "vtt"] {
                    fs::write(root.join(format!("A.{language}{flag}.{format}")), b"text")?;
                }
            }
        }
        assert!(list(&root, media).is_err());
        assert!(read(&root, media, "A.en.srt").is_err());
        Ok(())
    }
}
