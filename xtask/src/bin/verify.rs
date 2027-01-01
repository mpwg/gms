// SPDX-License-Identifier: AGPL-3.0-or-later

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::process::{Command, Stdio};

fn cargo(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO"));
    cmd.args(args);
    cmd
}

fn check(cmd: &mut Command) -> Result<(), Box<dyn Error>> {
    let status = cmd.status()?;
    if !status.success() {
        return Err(format!("{cmd:?} exited with {status}").into());
    }
    Ok(())
}

fn read(cmd: &mut Command) -> Result<String, Box<dyn Error>> {
    let output = cmd.stderr(Stdio::inherit()).output()?;
    if !output.status.success() {
        return Err(format!("{cmd:?} exited with {}", output.status).into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn main() -> Result<(), Box<dyn Error>> {
    check(&mut cargo(&["fmt", "--all", "--", "--check"]))?;
    check(&mut cargo(&[
        "run", "--locked", "-p", "xtask", "--bin", "license",
    ]))?;
    check(&mut cargo(&[
        "run",
        "--locked",
        "-p",
        "xtask",
        "--bin",
        "dependencies",
    ]))?;
    check(&mut cargo(&[
        "clippy",
        "--locked",
        "--workspace",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ]))?;
    check(&mut cargo(&["test", "--workspace", "--locked"]))?;
    check(
        cargo(&["doc", "--workspace", "--locked", "--no-deps"]).env("RUSTDOCFLAGS", "-D warnings"),
    )?;
    let output = read(&mut cargo(&[
        "build",
        "--release",
        "--locked",
        "-p",
        "gms-server",
        "-p",
        "gms-transcoder",
        "--message-format=json-render-diagnostics",
    ]))?;
    for (name, path) in inspect_build(&output)? {
        let (tool, flag) = match std::env::consts::OS {
            "macos" => ("otool", "-L"),
            "linux" => ("readelf", "-d"),
            other => return Err(format!("Missing binary inspector for {other}").into()),
        };
        let report = read(Command::new(tool).env("LC_ALL", "C").arg(flag).arg(path))?;
        eprintln!("{name} system runtime: {:?}", native_links(&name, &report)?);
    }
    Ok(())
}

fn inspect_build(output: &str) -> Result<BTreeMap<String, String>, String> {
    let mut artifacts = BTreeMap::new();
    for line in output.lines() {
        let event: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        match event["reason"].as_str() {
            Some("compiler-artifact") if event["target"]["kind"][0] == "bin" => {
                if let (Some(name @ ("gms-server" | "gms-transcoder")), Some(path)) = (
                    event["target"]["name"].as_str(),
                    event["executable"].as_str(),
                ) {
                    artifacts.insert(name.to_owned(), path.to_owned());
                }
            }
            Some("build-script-executed") => {
                let libs = event["linked_libs"]
                    .as_array()
                    .ok_or("Missing linked_libs")?;
                let package = &event["package_id"];
                if !libs.is_empty() {
                    return Err(format!("Unreviewed native links from {package}: {libs:?}"));
                }
                eprintln!("build.rs {package} (no native links)");
            }
            _ => {}
        }
    }
    if artifacts.len() != 2 {
        return Err("Both release binaries must be present".into());
    }
    Ok(artifacts)
}

// System runtimes used by Rust on the two build targets. Additional native
// libraries need a separate review before they can enter a release.
fn native_links(binary: &str, output: &str) -> Result<BTreeSet<String>, String> {
    let mut links = BTreeSet::new();
    for line in output.lines() {
        let name = if let Some((_, rest)) = line.split_once("(NEEDED)") {
            rest.split_once('[')
                .and_then(|(_, s)| s.strip_suffix(']'))
                .ok_or("Malformed NEEDED entry")?
        } else if let Some((path, _)) = line.trim_start().split_once(" (compatibility version ") {
            path
        } else {
            continue;
        };
        match name {
            // SQLx uses whoami for the default PostgreSQL user. On Apple
            // platforms its bindings link both frameworks. libc links iconv.
            "/System/Library/Frameworks/SystemConfiguration.framework/Versions/A/SystemConfiguration"
            | "/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation"
            | "/usr/lib/libiconv.2.dylib"
                if binary == "gms-server" && line.contains(" (compatibility version ") =>
            {
                links.insert(name.to_owned());
            }
            "/usr/lib/libSystem.B.dylib"
            | "libc.so.6"
            | "libm.so.6"
            | "libgcc_s.so.1"
            | "libpthread.so.0"
            | "libdl.so.2"
            | "ld-linux-x86-64.so.2"
            | "ld-linux-aarch64.so.1" => {
                links.insert(name.to_owned());
            }
            _ => return Err(format!("Unreviewed native dependency {name}")),
        }
    }
    if links.is_empty() {
        return Err("No runtime library records found".into());
    }
    Ok(links)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_both_artifacts_and_build_script_linkage() {
        let server = r#"{"reason":"compiler-artifact","target":{"name":"gms-server","kind":["bin"]},"executable":"out/server"}"#;
        let worker = r#"{"reason":"compiler-artifact","target":{"name":"gms-transcoder","kind":["bin"]},"executable":"out/worker"}"#;
        let build = format!("{server}\n{worker}\n");
        let artifacts = inspect_build(&build).unwrap();
        assert_eq!(
            artifacts.get("gms-transcoder").map(String::as_str),
            Some("out/worker")
        );
        assert_eq!(
            artifacts.get("gms-server").map(String::as_str),
            Some("out/server")
        );
        assert!(inspect_build(server).is_err());
        let native = r#"{"reason":"build-script-executed","package_id":"codec","linked_libs":["static=avformat"]}"#;
        assert!(
            inspect_build(&format!("{build}{native}"))
                .unwrap_err()
                .contains("avformat")
        );
        assert!(inspect_build(&format!("{build}not json")).is_err());
    }

    #[test]
    fn reads_linux_and_macos_runtime_links() {
        let elf = "Dynamic section at offset 0x3000 contains 23 entries:\n 0x0001 (NEEDED) Shared library: [libc.so.6]\n 0x001 (NEEDED) Shared library: [libgcc_s.so.1]";
        assert_eq!(
            native_links("gms-server", elf).unwrap(),
            BTreeSet::from(["libc.so.6".into(), "libgcc_s.so.1".into()])
        );
        let mach = "target/debug/gms-server:\n\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1359.40.3)";
        assert_eq!(
            native_links("gms-transcoder", mach).unwrap(),
            BTreeSet::from(["/usr/lib/libSystem.B.dylib".into()])
        );
    }

    #[test]
    fn postgres_macos_libraries_are_reviewed_for_the_server_only() {
        let paths = [
            "/System/Library/Frameworks/SystemConfiguration.framework/Versions/A/SystemConfiguration",
            "/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation",
            "/usr/lib/libiconv.2.dylib",
        ];
        for path in paths {
            let report = format!("\t{path} (compatibility version 1.0.0, current version 1.0.0)");
            assert_eq!(
                native_links("gms-server", &report).unwrap(),
                BTreeSet::from([path.to_owned()])
            );
            assert!(native_links("gms-transcoder", &report).is_err());
            assert!(
                native_links(
                    "gms-server",
                    &report
                        .replace("/usr/lib/", "/opt/")
                        .replace("/System/", "/opt/")
                )
                .is_err()
            );
        }
    }

    #[test]
    fn rejects_unknown_libraries_and_inconclusive_reports() {
        for report in [
            "0x0001 (NEEDED) Shared library: [libavcodec.so.62]",
            "program:\n\t/opt/lib/libunreviewed.dylib (compatibility version 1.0.0, current version 1.0.0)",
            "0x0001 (NEEDED) Shared library: [libc.so.6]\n0x0001 (NEEDED) broken",
            "",
        ] {
            assert!(native_links("gms-server", report).is_err(), "{report}");
        }
    }
}
