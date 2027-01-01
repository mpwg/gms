// SPDX-License-Identifier: AGPL-3.0-or-later

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Project(PathBuf);

impl Project {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("gms-license-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let project = Self(path);
        project.git(&["init", "-q"]);
        project
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(&self.0)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}: {status}");
    }

    fn write(&self, path: &str, data: impl AsRef<[u8]>) {
        let file = self.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, data).unwrap();
    }

    fn check(&self) -> Output {
        Command::new(env!("CARGO_BIN_EXE_license"))
            .arg(&self.0)
            .output()
            .unwrap()
    }

    fn expect_success(&self) {
        let result = self.check();
        assert!(result.status.success(), "{result:?}");
    }

    fn expect_error(&self, path: &str, expected: &str) {
        let result = self.check();
        let errors = String::from_utf8(result.stderr).unwrap();
        assert_eq!(result.status.code(), Some(1), "{path}: {errors}");
        assert!(
            errors.lines().any(|line| line
                .strip_prefix(path)
                .is_some_and(|error| error.starts_with(": ") && error.contains(expected))),
            "{path}: {errors}"
        );
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn accepts_rust_sql_and_markdown_without_adding_files() {
    let project = Project::new("headers");
    project.write(
        "main.rs",
        "// SPDX-License-Identifier: AGPL-3.0-or-later\nfn main() {}\n",
    );
    project.write(
        "init.sql",
        "-- SPDX-License-Identifier: AGPL-3.0-or-later\nSELECT 1;\n",
    );
    project.write(
        "README.md",
        "<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->\n# Test\n",
    );
    project.expect_success();
    let mut files: Vec<_> = fs::read_dir(&project.0)
        .unwrap()
        .map(|f| f.unwrap().file_name())
        .collect();
    files.sort();
    assert_eq!(files, [".git", "README.md", "init.sql", "main.rs"]);
}

#[test]
fn rejects_missing_wrong_or_misplaced_headers_with_path_and_expected_license() {
    let project = Project::new("invalid");
    let path = "tests/invalid header.rs";
    for data in [
        "fn main() {}\n",
        "// SPDX-License-Identifier: AGPL-3.0-only\n",
        "// SPDX-License-Identifier: AGPL-3.0-or-later OR MIT\n",
        "\n// SPDX-License-Identifier: AGPL-3.0-or-later\n",
        "# SPDX-License-Identifier: AGPL-3.0-or-later\n",
    ] {
        project.write(path, data);
        project.expect_error(
            path,
            "Expected header: // SPDX-License-Identifier: AGPL-3.0-or-later",
        );
    }
}

#[test]
fn preserves_docker_directive_image_and_lockfile() {
    let project = Project::new("docker");
    let files: [(&str, &[u8]); 3] = [
        ("Dockerfile", b"# syntax=docker/dockerfile:1\n# SPDX-License-Identifier: AGPL-3.0-or-later\nFROM scratch\n"),
        ("logo.png", b"\x89PNG\r\n\x1a\n"),
        ("Cargo.lock", b"version = 4\n"),
    ];
    for (name, data) in files {
        project.write(name, data);
    }
    project.expect_success();
    for (name, data) in files {
        assert_eq!(fs::read(project.0.join(name)).unwrap(), data, "{name}");
    }
    project.write(
        "Dockerfile",
        "# ordinary comment\n# SPDX-License-Identifier: AGPL-3.0-or-later\n",
    );
    project.expect_error("Dockerfile", "# SPDX-License-Identifier: AGPL-3.0-or-later");
}

#[test]
fn checks_project_formats_and_preserves_a_shebang() {
    let project = Project::new("syntax");
    for name in [
        ".gitignore",
        ".dockerignore",
        ".github/workflows/rust.yml",
        "project.toml",
        "contracts/list.tsv",
    ] {
        project.write(name, "# SPDX-License-Identifier: AGPL-3.0-or-later\r\n");
    }
    project.write(
        "check",
        "#!/bin/sh\n# SPDX-License-Identifier: AGPL-3.0-or-later\n",
    );
    project.write(
        "admin.ts",
        "// SPDX-License-Identifier: AGPL-3.0-or-later\n",
    );
    project.write(
        "admin.css",
        "/* SPDX-License-Identifier: AGPL-3.0-or-later */\n",
    );
    project.expect_success();
    project.write("check", "#!/bin/sh\n");
    project.expect_error("check", "# SPDX-License-Identifier: AGPL-3.0-or-later");
}

#[test]
fn excludes_unmodified_third_party_files_build_outputs_and_commentless_formats() {
    let project = Project::new("exceptions");
    project.write("LICENSE", "GNU AFFERO GENERAL PUBLIC LICENSE\n");
    project.write("third_party/lib.rs", "// SPDX-License-Identifier: MIT\n");
    project.write("vendor/other/Cargo.toml", "[package]\nlicense = 'MIT'\n");
    project.write("generated/api.rs", "struct Api;\n");
    project.write("dist/browser.js", "");
    project.write("fixture.json", "{}\n");
    project.write("fixture.data", [0, 0xff]);
    project.expect_success();
    project.write(
        "fixture.json.license",
        "SPDX-License-Identifier: AGPL-3.0-or-later\n",
    );
    project.expect_error("fixture.json.license", ".license");
}

#[test]
fn checks_tracked_and_new_files_respecting_git_ignores() {
    let project = Project::new("git");
    project.write("tracked.rs", "");
    project.git(&["add", "tracked.rs"]);
    project.write(
        ".gitignore",
        "# SPDX-License-Identifier: AGPL-3.0-or-later\ntracked.rs\nignored.rs\n",
    );
    project.write("ignored.rs", "");
    project.expect_error("tracked.rs", "AGPL-3.0-or-later");
    project.write(
        "tracked.rs",
        "// SPDX-License-Identifier: AGPL-3.0-or-later\n",
    );
    project.expect_success();
    project.write("new.sql", "// SPDX-License-Identifier: AGPL-3.0-or-later\n");
    project.expect_error("new.sql", "-- SPDX-License-Identifier: AGPL-3.0-or-later");
}

#[test]
fn checks_renamed_files_at_their_current_location() {
    let project = Project::new("renamed");
    project.write(
        "old.md",
        "<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->\n",
    );
    project.git(&["add", "old.md"]);
    fs::rename(project.0.join("old.md"), project.0.join("new.md")).unwrap();
    project.expect_success();
    project.write("new.md", "# SPDX-License-Identifier: AGPL-3.0-or-later\n");
    project.expect_error(
        "new.md",
        "<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->",
    );
}

#[cfg(unix)]
#[test]
fn does_not_follow_links_to_external_files() {
    let project = Project::new("link");
    let external = Project::new("external");
    external.write("other.rs", "// SPDX-License-Identifier: MIT\n");
    std::os::unix::fs::symlink(external.0.join("other.rs"), project.0.join("link.rs")).unwrap();
    project.expect_success();
}

#[test]
fn accepts_a_leading_xml_declaration_but_not_a_shebang_in_markdown() {
    let project = Project::new("prolog");
    project.write(
        "icon.svg",
        "<?xml version=\"1.0\"?>\n<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->\n<svg/>\n",
    );
    project.expect_success();
    project.write(
        "file.md",
        "#!/bin/sh\n<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->\n",
    );
    project.expect_error(
        "file.md",
        "<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->",
    );
}

#[test]
fn requires_an_exact_license_in_each_package_even_with_a_correct_header() {
    let project = Project::new("package");
    let path = "app/Cargo.toml";
    let package = "# SPDX-License-Identifier: AGPL-3.0-or-later\n[package]\nname = 'app'\n";
    project.write(path, format!("{package}license = 'AGPL-3.0-or-later'\n"));
    project.expect_success();
    for declaration in [
        "",
        "license = 'AGPL-3.0-only'",
        "license = 'AGPL-3.0-or-later OR MIT'",
        "license.workspace = true",
    ] {
        project.write(path, format!("{package}{declaration}\n"));
        project.expect_error(path, "AGPL-3.0-or-later");
    }
}

#[test]
fn resolves_the_declared_workspace_license_for_members() {
    let project = Project::new("workspace");
    let workspace = "# SPDX-License-Identifier: AGPL-3.0-or-later\n[workspace]\nmembers = ['apps/app']\n[workspace.package]\n";
    let member = "apps/app/Cargo.toml";
    project.write(member, "# SPDX-License-Identifier: AGPL-3.0-or-later\n[package]\nname = 'app'\nlicense.workspace = true\n");
    project.write(
        "Cargo.toml",
        format!("{workspace}license = 'AGPL-3.0-or-later'\n"),
    );
    project.expect_success();
    project.write("Cargo.toml", format!("{workspace}license = 'MIT'\n"));
    project.expect_error("Cargo.toml", "AGPL-3.0-or-later");
    project.expect_error(member, "AGPL-3.0-or-later");
    project.write("Cargo.toml", workspace);
    project.expect_error(member, "AGPL-3.0-or-later");
}

#[test]
fn keeps_required_first_lines_before_the_header() {
    let project = Project::new("order");
    project.write(
        "Dockerfile",
        "# SPDX-License-Identifier: AGPL-3.0-or-later\n# syntax=docker/dockerfile:1\n",
    );
    project.write(
        "test.sh",
        "# SPDX-License-Identifier: AGPL-3.0-or-later\n#!/bin/sh\n",
    );
    project.expect_error("Dockerfile", "parser directive must precede the header");
    project.expect_error("test.sh", "shebang must precede the header");
}
