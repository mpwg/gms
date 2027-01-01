// SPDX-License-Identifier: AGPL-3.0-or-later

//! Create one private directory of Compose file secrets outside the workspace.

use rustix::fs::{self, Mode, OFlags};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::path::{Component, Path};
use std::process::ExitCode;

const USAGE: &str = "usage: deployment_secrets /absolute/new-directory";

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let (Some(output), None) = (args.next(), args.next()) else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    if output == "--help" || output == "-h" {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask has a parent");
    let mut values = [[0; 32]; 3];
    for bytes in &mut values {
        if getrandom::fill(bytes).is_err() {
            eprintln!("Could not obtain operating system randomness.");
            return ExitCode::FAILURE;
        }
    }
    match create(Path::new(&output), workspace, values) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("deployment_secrets: {message}");
            ExitCode::FAILURE
        }
    }
}

fn create(output: &Path, workspace: &Path, values: [[u8; 32]; 3]) -> Result<(), &'static str> {
    const INVALID: &str = "Use an absolute physical path outside the repository.";
    const UNAVAILABLE: &str = "The parent must exist and contain no symlinks.";
    const INCOMPLETE: &str =
        "Could not finish the new secret directory. Do not use partial output.";

    let name = output.file_name().ok_or(INVALID)?;
    let parent = output
        .parent()
        .and_then(|p| p.strip_prefix("/").ok())
        .ok_or(INVALID)?;
    let repo = fs::stat(workspace).map_err(|_| "Cannot identify the workspace.")?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = fs::open("/", flags, Mode::empty()).map_err(|_| UNAVAILABLE)?;
    for component in parent.components() {
        let Component::Normal(part) = component else {
            return Err(INVALID);
        };
        dir = fs::openat(&dir, part, flags, Mode::empty()).map_err(|_| UNAVAILABLE)?;
        // Compare identities so that other spellings on case-insensitive
        // filesystems cannot place deployment secrets under version control.
        let current = fs::fstat(&dir).map_err(|_| UNAVAILABLE)?;
        if (current.st_dev, current.st_ino) == (repo.st_dev, repo.st_ino) {
            return Err(INVALID);
        }
    }
    fs::mkdirat(&dir, name, Mode::RWXU)
        .map_err(|_| "Cannot create a private directory. Use a new name in a writable parent.")?;
    let folder = fs::openat(&dir, name, flags, Mode::empty()).map_err(|_| INCOMPLETE)?;
    if fs::fstat(&folder).map_err(|_| INCOMPLETE)?.st_mode & 0o7777 != 0o700 {
        return Err("The new directory must have permissions 0700.");
    }

    let [postgres, gms, master] = values;
    let gms = hex(gms);
    let url = format!("postgresql://gms:{gms}@database:5432/gms?sslmode=disable");
    for (name, value) in [
        ("postgres_password", hex(postgres).as_bytes()),
        ("gms_password", gms.as_bytes()),
        ("database_url", url.as_bytes()),
        ("master_key", master.as_slice()),
    ] {
        write_secret(&folder, name, value).map_err(|_| INCOMPLETE)?;
    }
    Ok(())
}

fn hex(bytes: [u8; 32]) -> String {
    let mut result = String::with_capacity(64);
    for byte in bytes {
        write!(result, "{byte:02x}").expect("writing to a String is infallible");
    }
    result
}

fn write_secret(dir: &OwnedFd, name: &str, value: &[u8]) -> io::Result<()> {
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut file = File::from(fs::openat(dir, name, flags, Mode::RUSR | Mode::WUSR)?);
    file.write_all(value)?;
    // Compose bind mounts retain host permissions. Container UIDs differ,
    // while host access to all four files is gated by the 0700 directory.
    fs::fchmod(&file, Mode::RUSR | Mode::RGRP | Mode::ROTH)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
    use std::path::PathBuf;

    // Synthetic input only. These tests never invoke the production RNG.
    const VALUES: [[u8; 32]; 3] = [[0x05; 32], [0xab; 32], [0xff; 32]];

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(case: &str) -> Self {
            let path = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("gms-secrets-{}-{case}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            let dir = Self(path);
            fs::create_dir(dir.0.join("checkout")).unwrap();
            dir
        }

        fn generate(&self, output: &Path) -> Result<(), &'static str> {
            create(output, &self.0.join("checkout"), VALUES)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn writes_only_the_four_exact_compose_files_behind_a_private_directory() {
        let tmp = Scratch::new("files");
        let dir = tmp.0.join("secrets");
        tmp.generate(&dir).unwrap();
        assert!(dir.is_dir(), "the secret directory was not created");
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o7777, 0o700);
        assert_eq!(dir.read_dir().unwrap().count(), 4);
        let expected = [
            ("postgres_password", "05".repeat(32).into_bytes()),
            ("gms_password", "ab".repeat(32).into_bytes()),
            (
                "database_url",
                format!(
                    "postgresql://gms:{}@database:5432/gms?sslmode=disable",
                    "ab".repeat(32)
                )
                .into_bytes(),
            ),
            ("master_key", vec![0xff; 32]),
        ];
        for (name, bytes) in expected {
            let file = dir.join(name);
            let metadata = file.symlink_metadata().unwrap();
            assert!(metadata.is_file());
            assert_eq!(metadata.permissions().mode() & 0o7777, 0o444);
            assert!(
                fs::read(file).unwrap() == bytes,
                "unexpected {name} content"
            );
        }
    }

    #[test]
    fn refuses_existing_files_and_directories_even_when_empty_or_created_by_this_tool() {
        let tmp = Scratch::new("preserve");
        let dir = tmp.0.join("secrets");
        fs::create_dir(&dir).unwrap();
        assert!(tmp.generate(&dir).is_err());
        assert_eq!(dir.read_dir().unwrap().count(), 0);
        let file = dir.join("existing");
        fs::write(&file, b"keep").unwrap();
        assert!(tmp.generate(&file).is_err());
        assert_eq!(fs::read(file).unwrap(), b"keep");
        let deployed = tmp.0.join("deployed");
        tmp.generate(&deployed).unwrap();
        assert!(create(&deployed, &tmp.0.join("checkout"), [[1; 32]; 3]).is_err());
        assert!(fs::read(deployed.join("master_key")).unwrap() == VALUES[2]);
    }

    #[test]
    fn refuses_links_at_the_destination_or_in_any_parent() {
        let tmp = Scratch::new("links");
        let real = tmp.0.join("real");
        fs::create_dir(&real).unwrap();
        let alias = tmp.0.join("alias");
        symlink(&real, &alias).unwrap();
        assert!(tmp.generate(&alias).is_err());
        assert!(tmp.generate(&alias.join("private")).is_err());
        assert!(alias.is_symlink());
        assert_eq!(real.read_dir().unwrap().count(), 0);
        let dangling = tmp.0.join("dangling");
        symlink(real.join("missing"), &dangling).unwrap();
        assert!(tmp.generate(&dangling).is_err());
        assert!(!real.join("missing").exists());
    }

    #[test]
    fn rejects_relative_paths_traversal_and_anywhere_inside_the_workspace() {
        let tmp = Scratch::new("roots");
        let checkout = tmp.0.join("checkout");
        fs::create_dir(checkout.join("sub")).unwrap();
        for path in [
            PathBuf::from("relative"),
            tmp.0.join("checkout/../other"),
            checkout.join("secrets"),
            checkout.join("sub/secrets"),
            tmp.0.join("missing/parent"),
        ] {
            assert!(tmp.generate(&path).is_err());
        }
        assert_eq!(tmp.0.read_dir().unwrap().count(), 1);
        assert_eq!(checkout.join("sub").read_dir().unwrap().count(), 0);
    }
}
