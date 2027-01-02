// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read a bounded set of administrator-provided fallback fonts at startup.

use std::{
    ffi::OsStr,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
    time::SystemTime,
};

use gms_media::mkv::attachments::font_mime;
use rustix::fs::{self, AtFlags, Dir, FileType};

use super::{invalid_path, limit_exceeded, regular_file, root_directory};

pub struct Font {
    pub name: String,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    pub created: SystemTime,
    pub modified: SystemTime,
}

/// Snapshot single-link regular TTF/OTF files in basename order. Skip unsupported
/// files and fonts larger than 16 MiB. Fail the whole snapshot on I/O errors or
/// more than 4096 directory entries, 64 fonts or 32 MiB of font data.
pub fn load(root: &Path) -> io::Result<Vec<Font>> {
    let mut directory = Dir::new(root_directory(root)?)?;
    let mut entries = 4096usize;
    let mut budget = 32 * 1024 * 1024usize;
    let mut fonts = Vec::new();
    while let Some(entry) = directory.read() {
        let entry = entry?;
        let raw = entry.file_name().to_bytes();
        if matches!(raw, b"." | b"..") {
            continue;
        }
        entries = entries.checked_sub(1).ok_or_else(limit_exceeded)?;
        let Ok(name) = str::from_utf8(raw) else {
            continue;
        };
        if !Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf"))
        {
            continue;
        }
        let parent = directory.fd()?;
        let stat = fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            continue;
        }
        let (mut file, meta) = regular_file(parent, OsStr::new(name))?;
        if meta.nlink() != 1 || !(12..=16 * 1024 * 1024).contains(&meta.len()) {
            continue;
        }
        let mut signature = [0; 4];
        file.read_exact(&mut signature)?;
        let Some(mime) = font_mime(name, &signature) else {
            continue;
        };
        if fonts.len() >= 64 {
            return Err(limit_exceeded());
        }
        let size = meta.len() as usize;
        budget = budget.checked_sub(size).ok_or_else(limit_exceeded)?;
        let mut bytes = vec![0; size];
        bytes[..4].copy_from_slice(&signature);
        file.read_exact(&mut bytes[4..])?;
        let modified = meta.modified()?;
        let after = file.metadata()?;
        if after.nlink() != 1 || after.len() != meta.len() || after.modified()? != modified {
            return Err(invalid_path());
        }
        fonts.push(Font {
            name: name.into(),
            mime,
            bytes,
            // Some filesystems provide no birth time.
            created: meta.created().unwrap_or(modified),
            modified,
        });
    }
    fonts.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(fonts)
}

#[cfg(test)]
mod tests {
    use super::load;
    use rustix::fs::{CWD, Mode, mkfifoat};
    use std::{fs, io, os::unix::fs::symlink, path::Path};
    use tempfile::tempdir;

    // Synthetic sfnt signatures (RFC 8081 §4.4). No fonts are rendered.
    const TTF: &[u8] = b"\0\x01\0\0synthetic TrueType";
    const OTF: &[u8] = b"OTTOsynthetic OpenType";

    #[test]
    fn loads_only_safe_regular_fonts_directly_in_the_configured_directory() -> io::Result<()> {
        let dir = tempdir()?;
        let parent = dir.path().canonicalize()?;
        let root = parent.join("fallback");
        fs::create_dir(&root)?;
        fs::write(root.join("Sans.ttf"), TTF)?;
        fs::write(root.join("Bold.otf"), OTF)?;
        fs::write(root.join("bad\nname.ttf"), TTF)?;
        fs::write(root.join("Other.woff"), OTF)?;
        fs::write(root.join("Malformed.ttf"), OTF)?;
        fs::write(root.join("Short.otf"), b"OTTO")?;
        fs::create_dir(root.join("more"))?;
        fs::write(root.join("more/Nested.ttf"), TTF)?;
        fs::write(parent.join("outside.ttf"), TTF)?;
        fs::hard_link(parent.join("outside.ttf"), root.join("Alias.ttf"))?;
        symlink("../outside.ttf", root.join("Link.ttf"))?;
        mkfifoat(CWD, root.join("Pipe.ttf"), Mode::RUSR | Mode::WUSR)?;

        let fonts = load(&root)?;
        assert_eq!(fonts.len(), 2);
        assert_eq!(fonts[0].name, "Bold.otf");
        assert_eq!(fonts[0].mime, "font/otf");
        assert_eq!(fonts[0].bytes, OTF);
        assert_eq!(fonts[1].name, "Sans.ttf");
        assert_eq!(fonts[1].mime, "font/ttf");
        assert_eq!(fonts[1].bytes, TTF);
        Ok(())
    }

    #[test]
    fn rejects_missing_relative_and_redirected_directories() -> io::Result<()> {
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        fs::create_dir(root.join("fonts"))?;
        symlink(".", root.join("alias"))?;
        assert!(load(&root.join("missing")).is_err());
        assert!(load(Path::new(".")).is_err());
        assert!(load(&root.join("alias/fonts")).is_err());
        assert!(load(&root.join("fonts/../fonts")).is_err());
        Ok(())
    }

    #[test]
    fn rejects_a_snapshot_over_64_fonts_without_returning_a_partial_list() -> io::Result<()> {
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        for n in 0..64 {
            fs::write(root.join(format!("Face{n}.ttf")), TTF)?;
        }
        assert_eq!(load(&root)?.len(), 64);
        fs::write(root.join("Extra.ttf"), TTF)?;
        assert!(load(&root).is_err());
        Ok(())
    }

    #[test]
    fn skips_oversized_files_and_caps_the_snapshot_at_32_mib() -> io::Result<()> {
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        for (name, size) in [
            ("Large.ttf", 16 * 1024 * 1024 + 1),
            ("A.ttf", 16 * 1024 * 1024),
            ("B.ttf", 16 * 1024 * 1024),
        ] {
            let path = root.join(name);
            fs::write(&path, TTF)?;
            fs::OpenOptions::new()
                .write(true)
                .open(path)?
                .set_len(size)?;
        }
        assert_eq!(load(&root)?.len(), 2);
        fs::write(root.join("C.ttf"), TTF)?;
        assert!(load(&root).is_err());
        Ok(())
    }
}
