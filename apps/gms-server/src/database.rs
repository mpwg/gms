// SPDX-License-Identifier: AGPL-3.0-or-later

//! Resolve one PostgreSQL URL without exposing credentials in diagnostics.

use std::{env, fs, io::Read, path::Path};
use zeroize::Zeroizing;

const MAX_FILE_BYTES: u64 = 8192;
const INVALID_FILE: &str =
    "DATABASE_URL_FILE must point to a readable file containing one PostgreSQL URL (8 KiB maximum)";

pub(super) fn url() -> Result<Zeroizing<String>, &'static str> {
    match (
        env::var_os("DATABASE_URL"),
        env::var_os("DATABASE_URL_FILE"),
    ) {
        (None, None) => Err("DATABASE_URL or DATABASE_URL_FILE is required"),
        (Some(_), Some(_)) => Err("DATABASE_URL and DATABASE_URL_FILE are mutually exclusive"),
        (None, Some(path)) => from_file(Path::new(&path)),
        (Some(value), None) => {
            let url = Zeroizing::new(
                value
                    .into_string()
                    .map_err(|_| "DATABASE_URL must be UTF-8")?,
            );
            if !postgres(&url) {
                return Err("DATABASE_URL must be a PostgreSQL connection URL");
            }
            Ok(url)
        }
    }
}

fn postgres(url: &str) -> bool {
    url.starts_with("postgresql://") || url.starts_with("postgres://")
}

fn from_file(path: &Path) -> Result<Zeroizing<String>, &'static str> {
    // Exclude special files before opening them, in particular blocking FIFOs.
    // The read itself is bounded even if the file grows after this check.
    if !path.is_file() {
        return Err(INVALID_FILE);
    }
    let file = fs::File::open(path).map_err(|_| INVALID_FILE)?;
    let mut url = Zeroizing::new(String::with_capacity(MAX_FILE_BYTES as usize + 1));
    file.take(MAX_FILE_BYTES + 1)
        .read_to_string(&mut url)
        .map_err(|_| INVALID_FILE)?;
    if url.len() > MAX_FILE_BYTES as usize {
        return Err(INVALID_FILE);
    }
    if url.ends_with('\n') {
        url.pop();
        if url.ends_with('\r') {
            url.pop();
        }
    }
    if !postgres(&url)
        || matches!(url.as_str(), "postgresql://" | "postgres://")
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
        || url::Url::parse(&url).is_err()
    {
        return Err(INVALID_FILE);
    }
    Ok(url)
}
