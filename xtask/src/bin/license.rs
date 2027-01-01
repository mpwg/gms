// SPDX-License-Identifier: AGPL-3.0-or-later

use std::env;
use std::error::Error;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitCode};

const LICENSE: &str = "AGPL-3.0-or-later";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    if let Some(root) = args.next() {
        if args.next().is_some() {
            return Err("Aufruf: license [Projektverzeichnis]".into());
        }
        env::set_current_dir(root)?;
    }
    let files = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()?;
    if !files.status.success() {
        return Err(String::from_utf8_lossy(&files.stderr).into_owned().into());
    }

    let mut failures = 0;
    for name in std::str::from_utf8(&files.stdout)?.split_terminator('\0') {
        if let Err(error) = check(Path::new(name)) {
            eprintln!("{name}: {error}");
            failures += 1;
        }
    }
    if failures > 0 {
        return Err(format!("{failures} Lizenzfehler").into());
    }
    Ok(())
}

// Nur unveränderte Fremdquellen und erzeugte Ausgaben in diesen Verzeichnissen ablegen.
// Lizenztexte, Lockdateien und Formate ohne Kommentarsyntax behalten ihren Originalinhalt.
fn exempt(path: &Path, name: &str, extension: &str) -> bool {
    ["vendor", "third_party", "target", "generated", "dist"]
        .iter()
        .any(|dir| path.starts_with(dir))
        || matches!(name, "LICENSE" | "COPYING" | "LICENSE.md" | "COPYING.md")
        || matches!(extension, "lock" | "json" | "jsonl" | "csv" | "txt")
        || matches!(
            extension,
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "woff2" | "wasm"
        )
}

fn docker_directive(line: &str) -> bool {
    let Some((key, value)) = line.strip_prefix('#').and_then(|line| line.split_once('=')) else {
        return false;
    };
    ["syntax", "escape", "check"]
        .iter()
        .any(|name| key.trim().eq_ignore_ascii_case(name))
        && !value.trim().is_empty()
}

fn shebang(line: &str) -> bool {
    line.strip_prefix("#!")
        .is_some_and(|rest| rest.trim_start().starts_with('/'))
}

fn check(path: &Path) -> Result<(), Box<dyn Error>> {
    // Der Git-Index enthält auch gelöschte Dateien und Links auf fremde Quellen.
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
        Ok(metadata) if !metadata.is_file() => return Ok(()),
        Ok(_) => {}
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if name.ends_with(".license") {
        return Err("Keine .license-Begleitdateien verwenden.".into());
    }
    if exempt(path, name, ext) {
        return Ok(());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(8192).read_to_end(&mut bytes)?;
    let docker = name == "Dockerfile" || name.starts_with("Dockerfile.") || ext == "dockerfile";
    let source = String::from_utf8_lossy(&bytes);
    let mut lines = source.lines().peekable();
    let script = matches!(ext, "" | "rs" | "ts" | "tsx" | "sh" | "bash" | "zsh");
    let has_shebang = script && lines.peek().is_some_and(|line| shebang(line));
    let tag = format!("SPDX-License-Identifier: {LICENSE}");
    let expected = match ext {
        _ if docker => format!("# {tag}"),
        "rs" | "ts" | "tsx" => format!("// {tag}"),
        "sql" => format!("-- {tag}"),
        "md" | "html" | "svg" | "xml" => format!("<!-- {tag} -->"),
        "css" => format!("/* {tag} */"),
        "toml" | "yaml" | "yml" | "tsv" | "sh" | "bash" | "zsh" => format!("# {tag}"),
        _ if has_shebang
            || matches!(
                name,
                ".gitignore" | ".dockerignore" | ".gitattributes" | ".editorconfig"
            ) =>
        {
            format!("# {tag}")
        }
        // Binärdaten ohne bekannte Dateiendung anhand eines Nullbytes erkennen.
        _ if bytes.contains(&0) => return Ok(()),
        _ => {
            return Err("Unbekanntes Dateiformat. Kommentarsyntax oder Ausnahme festlegen.".into());
        }
    };
    if docker {
        while lines.next_if(|line| docker_directive(line)).is_some() {}
    } else if has_shebang
        || matches!(ext, "svg" | "xml")
            && lines
                .peek()
                .is_some_and(|line| line.starts_with("<?xml ") && line.ends_with("?>"))
    {
        lines.next();
    }
    if lines.next() != Some(&expected) {
        return Err(format!("Erwarteter Dateikopf: {expected}").into());
    }
    if let Some(next) = lines.next() {
        if docker && docker_directive(next) {
            return Err("Die Parserdirektive muss vor dem Dateikopf stehen.".into());
        }
        if script && shebang(next) {
            return Err("Die Shebang muss vor dem Dateikopf stehen.".into());
        }
    }
    if name == "Cargo.toml" {
        check_manifest(path)?;
    }
    Ok(())
}

fn workspace_license(workspace: &toml::Value) -> Option<&toml::Value> {
    workspace.get("package")?.get("license")
}

fn inherits_license(path: &Path) -> Result<bool, Box<dyn Error>> {
    for dir in path.ancestors().skip(1) {
        let candidate = dir.join("Cargo.toml");
        if !candidate.is_file() || candidate.is_symlink() {
            continue;
        }
        let manifest = fs::read_to_string(candidate)?.parse::<toml::Table>()?;
        if let Some(workspace) = manifest.get("workspace") {
            return Ok(workspace_license(workspace).and_then(toml::Value::as_str) == Some(LICENSE));
        }
    }
    Ok(false)
}

fn check_manifest(path: &Path) -> Result<(), Box<dyn Error>> {
    let manifest = fs::read_to_string(path)?.parse::<toml::Table>()?;
    if let Some(license) = manifest.get("workspace").and_then(workspace_license)
        && license.as_str() != Some(LICENSE)
    {
        return Err(format!("workspace.package.license muss {LICENSE} sein.").into());
    }
    let Some(package) = manifest.get("package") else {
        return Ok(());
    };
    let license = package.get("license");
    if license.and_then(toml::Value::as_str) == Some(LICENSE) {
        return Ok(());
    }
    if license
        .and_then(|table| table.get("workspace"))
        .and_then(toml::Value::as_bool)
        == Some(true)
        && inherits_license(path)?
    {
        return Ok(());
    }
    Err(format!("package.license muss {LICENSE} sein oder diesen Wert erben.").into())
}
