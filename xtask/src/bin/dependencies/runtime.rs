// SPDX-License-Identifier: AGPL-3.0-or-later

//! Classify supplied runtime and image inventories. No binaries are executed.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    loaded: BTreeSet<Library>,
    shipped: BTreeSet<Library>,
    boundaries: Vec<Boundary>,
}

#[derive(Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(deny_unknown_fields)]
struct Library {
    name: String,
    version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Boundary {
    name: String,
    version: String,
    kind: Kind,
    purpose: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    System,
    Driver,
}

pub(super) fn review(input: &[u8], violations: &mut Vec<String>) -> Result<Value, Box<dyn Error>> {
    let Inventory {
        loaded,
        shipped,
        boundaries,
    } = serde_json::from_slice(input)?;
    let mut reviews = BTreeMap::new();
    for boundary in boundaries {
        let Boundary {
            name,
            version,
            kind,
            purpose,
        } = boundary;
        if purpose.trim().is_empty() {
            return Err("Missing system or driver purpose".into());
        }
        if reviews
            .insert(Library { name, version }, (kind, purpose))
            .is_some()
        {
            return Err("Duplicate native boundary review".into());
        }
    }

    let mut libraries = Vec::new();
    for library in loaded.union(&shipped) {
        let Library { name, version } = library;
        let file = name.rsplit(['/', '\\']).next().unwrap_or_default();
        if [file, name, version]
            .iter()
            .any(|s| s.trim().is_empty() || s.trim() != *s || s.contains(char::is_control))
        {
            return Err("Invalid library name or version".into());
        }
        let mut entry = json!({
            "name":name, "version":version,
            "loaded":loaded.contains(library), "shipped":shipped.contains(library)
        });
        // Match reviews by full identity. A native codec stays forbidden
        // even if the inventory describes it as a system component.
        let review = reviews.remove(library);
        if forbidden_file(file) {
            entry["status"] = json!("forbidden");
            violations.push(format!("Forbidden runtime dependency {name} {version}"));
        } else if let Some((kind, purpose)) = review {
            entry["status"] = json!("boundary");
            entry["kind"] = json!(kind);
            entry["purpose"] = json!(purpose);
        } else {
            entry["status"] = json!("unreviewed");
            violations.push(format!("Unreviewed runtime dependency {name} {version}"));
        }
        libraries.push(entry);
    }
    if !reviews.is_empty() {
        violations.push("Native boundary review without matching inventory entry".into());
    }
    Ok(json!({"libraries":libraries,"codec_evidence":false}))
}

fn forbidden_file(file: &str) -> bool {
    if super::forbidden(file) {
        return true;
    }
    // Cover Unix sonames, versioned dylibs and Windows names like libopus-0.dll.
    let name = file.to_ascii_lowercase().replace('_', "-");
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem
        .rsplit_once('-')
        .filter(|(_, suffix)| suffix.bytes().all(|b| b.is_ascii_digit()))
        .map_or(stem, |(stem, _)| stem);
    let codec = stem.strip_prefix("lib").unwrap_or(stem);
    // These are runtime library names. The same words can identify pure
    // Rust implementations in a package or Cargo feature.
    super::CODECS.contains(&codec)
        || matches!(
            codec,
            "svtav1enc" | "svtav1dec" | "gav1" | "flac" | "a52" | "dca" | "ass"
        )
}
