// SPDX-License-Identifier: AGPL-3.0-or-later

#[path = "dependencies/runtime.rs"]
mod runtime;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Metadata {
    workspace_members: Vec<String>,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    name: String,
    version: String,
    source: Option<String>,
    license: Option<String>,
    license_file: Option<String>,
    links: Option<String>,
    manifest_path: PathBuf,
    targets: Vec<Target>,
    dependencies: Vec<Dependency>,
}

impl Package {
    fn build_script(&self) -> Result<Option<&Path>, Box<dyn Error>> {
        let Some(script) = self
            .targets
            .iter()
            .find(|target| target.kind.iter().any(|kind| kind == "custom-build"))
        else {
            return Ok(None);
        };
        let dir = self
            .manifest_path
            .parent()
            .ok_or("Missing manifest directory")?;
        Ok(Some(script.src_path.strip_prefix(dir)?))
    }
}

#[derive(Deserialize)]
struct Target {
    kind: Vec<String>,
    src_path: PathBuf,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    optional: bool,
}

#[derive(Default)]
struct Selection {
    features: BTreeSet<String>,
    dependencies: BTreeSet<String>,
    path: Vec<String>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn cargo(args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = Command::new(env!("CARGO")).args(args).output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

// With weak features such as "indexmap?/std", Cargo metadata can include
// inactive packages. Use cargo tree to find the active dependencies and features.
fn selection(tree: &str) -> Result<BTreeMap<String, Selection>, Box<dyn Error>> {
    let mut active = BTreeMap::<String, Selection>::new();
    let mut path = Vec::new();
    let mut roots = Vec::new();
    let mut dependencies = BTreeSet::new();
    for line in tree.lines().filter(|s| !s.is_empty()) {
        let mut fields = line.splitn(3, '\t');
        let depth: usize = fields
            .next()
            .ok_or("Missing dependency depth in cargo tree")?
            .parse()?;
        let features = fields.next().ok_or("Missing features in cargo tree")?;
        let mut package = fields
            .next()
            .ok_or("Missing package in cargo tree")?
            .split_whitespace();
        let name = package.next().ok_or("Missing package name")?;
        let version = package.next().ok_or("Missing package version")?;
        let label = format!("{name} {version}");
        if depth > path.len() {
            return Err(format!("Invalid dependency path for {label}").into());
        }
        path.truncate(depth);
        if let Some(parent) = path.last() {
            dependencies.insert(label.clone());
            active
                .get_mut(parent)
                .ok_or("Missing parent package")?
                .dependencies
                .insert(label.clone());
        } else {
            roots.push(label.clone());
        }
        path.push(label.clone());
        let node = active.entry(label).or_default();
        node.features
            .extend(features.split_terminator(',').map(str::to_owned));
    }
    // Cargo marks repeated subtrees with (*). Trace paths from applications first,
    // then from the remaining members to cover cycles in dev-dependencies.
    roots.sort_by_key(|name| dependencies.contains(name));
    for root in roots {
        let mut pending = VecDeque::from([(root, Vec::new())]);
        while let Some((name, mut path)) = pending.pop_front() {
            let node = active
                .get_mut(&name)
                .ok_or("Package missing from the dependency tree")?;
            if !node.path.is_empty() {
                continue;
            }
            path.push(name);
            for child in &node.dependencies {
                pending.push_back((child.clone(), path.clone()));
            }
            node.path = path;
        }
    }
    Ok(active)
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mut violations = Vec::new();
    let runtime = match args.as_slice() {
        [] => None,
        [flag, path] if flag == "--runtime" => {
            Some(runtime::review(&std::fs::read(path)?, &mut violations)?)
        }
        _ => return Err("Usage: dependencies [--runtime <inventory.json>]".into()),
    };
    let metadata: Metadata =
        serde_json::from_str(&cargo(&["metadata", "--locked", "--format-version", "1"])?)?;
    let selected = selection(&cargo(&[
        "tree",
        "--workspace",
        "--locked",
        "--target",
        "all",
        "--prefix",
        "depth",
        "--format",
        "\t{f}\t{p}",
        "--color",
        "never",
    ])?)?;
    let mut packages = BTreeMap::new();
    for pkg in &metadata.packages {
        let label = format!("{} v{}", pkg.name, pkg.version);
        if packages.insert(label.clone(), pkg).is_some() {
            return Err(format!("Cannot identify {label} uniquely across multiple sources").into());
        }
    }

    let mut report = Vec::new();
    for (label, node) in &selected {
        let pkg = packages
            .get(label)
            .ok_or_else(|| format!("Missing metadata for {label}"))?;
        let inactive: BTreeSet<_> = pkg
            .dependencies
            .iter()
            .filter(|dep| {
                dep.optional
                    && !node
                        .dependencies
                        .iter()
                        .any(|d| packages.get(d).is_some_and(|p| p.name == dep.name))
            })
            .map(|dep| &dep.name)
            .collect();
        for token in std::iter::once(&pkg.name)
            .chain(&pkg.links)
            .chain(&node.features)
        {
            if forbidden(token) {
                violations.push(format!(
                    "Forbidden dependency {token} via {}",
                    node.path.join(" -> ")
                ));
            }
        }
        report.push(json!({
            "name": pkg.name,
            "version": pkg.version,
            "workspace": metadata.workspace_members.contains(&pkg.id),
            "source": pkg.source.as_deref().unwrap_or("path"),
            "license": pkg.license,
            "license_file": pkg.license_file,
            "build_script": pkg.build_script()?,
            "links": pkg.links,
            "path": node.path,
            "features": node.features,
            "dependencies": node.dependencies,
            "inactive_optional": inactive
        }));
    }
    if report.is_empty() {
        return Err("The Cargo dependency tree is empty".into());
    }
    let mut output = json!({"packages": report, "violations": violations});
    if let Some(runtime) = runtime {
        output["runtime"] = runtime;
    }
    println!("{output}");
    if !violations.is_empty() {
        return Err(violations.join("\n").into());
    }
    Ok(())
}

const CODECS: &[&str] = &[
    "x264", "x265", "openh264", "dav1d", "aom", "vpx", "de265", "fdk-aac", "mp3lame", "opus",
    "audiopus", "vorbis", "avif", "heif", "webp", "jpeg",
];

fn forbidden(name: &str) -> bool {
    let name = name.to_ascii_lowercase().replace('_', "-");
    if name.contains("ffmpeg") || name.contains("ffprobe") || name.contains("ffplay") {
        return true;
    }
    if name.split(['-', '.']).any(|part| {
        let part = part.trim_end_matches(|c: char| c.is_ascii_digit());
        matches!(part, "libav" | "avconv" | "avprobe" | "ffms")
            || matches!(
                part.strip_prefix("lib").unwrap_or(part),
                "avcodec"
                    | "avdevice"
                    | "avformat"
                    | "avfilter"
                    | "avutil"
                    | "avresample"
                    | "postproc"
                    | "swscale"
                    | "swresample"
            )
    }) {
        return true;
    }

    // Rust ports can share codec names with their C counterparts.
    // Exclude only known native libraries and their bindings.
    if matches!(name.as_str(), "x264" | "x265" | "openh264" | "dav1d") {
        return true;
    }
    name.strip_prefix("lib")
        .is_some_and(|lib| CODECS.contains(&lib))
        || name
            .split_once("-sys")
            .is_some_and(|(prefix, _)| CODECS.iter().any(|codec| prefix.ends_with(codec)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_wrappers_and_native_codec_bindings() {
        for name in [
            "FFmpeg",
            "rusty_ffmpeg",
            "ffmpeg-sys-next",
            "ffprobe",
            "ffplay",
            "libav",
            "libav-sys",
            "avcodec",
            "libavformat",
            "avcodec61",
            "libavutil.so.60",
            "libavfilter-sys",
            "swscale",
            "swresample",
            "libpostproc",
            "libx264",
            "openh264-sys2",
            "dav1d-sys",
            "libvpx-sys",
            "aom-sys",
            "libavif-sys",
            "fdk-aac-sys",
            "libopus_sys",
            "audiopus_sys",
            "libwebp-sys2",
            "libmp3lame-sys",
            "env-libvpx-sys",
        ] {
            assert!(forbidden(name), "{name}");
        }
    }

    #[test]
    fn allows_rust_codecs_and_unrelated_names() {
        for name in [
            "rav1e",
            "ravif",
            "av1-grain",
            "rust-av",
            "av-data",
            "symphonia",
            "libavocado",
            "postprocessing",
            "oxideav-av1",
            "ferrisma-dav1d",
            "ferrisma-libavif",
            "libwebp-rs",
            "libopus-rs",
            "libloading",
            "windows-sys",
        ] {
            assert!(!forbidden(name), "{name}");
        }
    }
}
