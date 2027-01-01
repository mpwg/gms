// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::SnapshotError;

/// Validate a relative path from a Unix media root without normalizing it.
pub fn relative_path(path: &str) -> Result<(), SnapshotError> {
    // Validate before passing these strings to Path, which normalizes
    // repeated separators and some dot components.
    if path.chars().any(|c| c.is_control() || c == '\\')
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
        || matches!(path.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', ..])
    {
        return Err(SnapshotError::InvalidData);
    }
    Ok(())
}

/// Validate a directory as reported by a service running in a Linux container.
pub fn validate_directory(directory: &str) -> Result<(), SnapshotError> {
    relative_path(
        directory
            .strip_prefix('/')
            .ok_or(SnapshotError::InvalidData)?,
    )
}

/// Strip one configured service root. Never search by filename or use
/// an untrusted absolute path to access the host filesystem.
pub fn relative_file<'a>(root: &str, path: &'a str) -> Result<&'a str, SnapshotError> {
    validate_directory(root)?;
    let relative = path
        .strip_prefix(root)
        .and_then(|suffix| suffix.strip_prefix('/'))
        .ok_or(SnapshotError::Conflict)?;
    relative_path(relative)?;
    Ok(relative)
}

/// Resolve the two optional API fields against the remote title directory.
/// The result is a service path, never a path that GMS may open directly.
pub fn file_path(
    directory: &str,
    absolute: Option<&str>,
    relative: Option<&str>,
) -> Result<String, SnapshotError> {
    if let Some(path) = absolute {
        let suffix = relative_file(directory, path)?;
        if relative.is_some_and(|value| value != suffix) {
            return Err(SnapshotError::Conflict);
        }
        return Ok(path.to_owned());
    }
    validate_directory(directory)?;
    let suffix = relative.ok_or(SnapshotError::Incomplete)?;
    relative_path(suffix)?;
    Ok(format!("{directory}/{suffix}"))
}
