// SPDX-License-Identifier: AGPL-3.0-or-later

//! Configured upper bound for media directories selected in the administration UI.

use std::{
    path::{Path, PathBuf},
    str::FromStr,
};

#[derive(Clone)]
pub struct LibraryRoot(PathBuf);

// Inspect the original spelling. Path::components would silently normalize
// repeated separators and embedded "." components.
fn normalized(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|tail| {
        !tail.contains(char::is_control)
            && !tail.contains('\\')
            && tail.split('/').all(|part| !matches!(part, "" | "." | ".."))
    })
}

impl FromStr for LibraryRoot {
    type Err = &'static str;

    fn from_str(path: &str) -> Result<Self, Self::Err> {
        if !normalized(path) {
            return Err("expected an absolute, normalized media directory path");
        }
        Ok(Self(path.into()))
    }
}

impl LibraryRoot {
    /// Check the lexical boundary before the store verifies the physical path.
    pub fn permits(&self, path: &Path) -> bool {
        path.to_str().is_some_and(normalized) && path.starts_with(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    #[test]
    fn permits_the_configured_directory_and_its_descendants_only() {
        let bound: LibraryRoot = "/media/Séries".parse().unwrap();
        for path in ["/media/Séries", "/media/Séries/Programme 1/Épisode"] {
            assert!(bound.permits(Path::new(path)));
        }
        for path in [
            "/media",
            "/media/Série",
            "/media/Séries 2",
            "/media/séries",
            "/other/media/Séries",
        ] {
            assert!(!bound.permits(Path::new(path)));
        }
    }

    #[test]
    fn rejects_non_normal_paths_in_configuration_and_form_submissions() {
        let bound: LibraryRoot = "/media".parse().unwrap();
        for path in [
            "",
            "/",
            "media",
            "//media",
            "/media/",
            "/media//shows",
            "/media/.",
            "/media/../etc",
            "/media/./films",
            "/media/films/..",
            "/media/tab\t",
            "/media/line\n",
            "/media/\0",
            "/media/\u{85}",
            "/media/a\\b",
        ] {
            assert!(path.parse::<LibraryRoot>().is_err(), "{path:?}");
            assert!(!bound.permits(Path::new(path)), "{path:?}");
        }
        assert!(!bound.permits(Path::new(OsStr::from_bytes(b"/media/\xff"))));
    }
}
