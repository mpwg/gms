<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Development

Build either program independently from the repository root.

```sh
cargo build --locked -p gms-server --bin gms-server
cargo build --locked -p gms-transcoder --bin gms-transcoder
```

Cargo places the binaries in `target/debug/` by default. Both share interface
types from `crates/gms-types`. Project checks live in `xtask`.

## Local and CI checks

Git, rustup and a native linker are required. The binary inspection step uses
`readelf` on Linux or `otool` on macOS. Run the same command as
[GitHub Actions](../.github/workflows/rust.yml) before pushing.

```sh
cargo run --locked -p xtask --bin verify
```

The check stops at the first failing step. It covers formatting, file headers,
dependency policy, Clippy, tests, documentation and both release builds. The
release check reads build-script link directives and direct runtime dependencies.
Dynamically loaded plugins and shipped container contents need separate checks.

## Focused checks

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo doc --workspace --locked --no-deps
cargo run --locked -p xtask --bin license
cargo run --locked -p xtask --bin dependencies > target/dependencies.json
```

The licence checker reads tracked and untracked files that Git does not ignore.
The dependency report lists enabled packages, features, build scripts, licences,
inactive optional dependencies and dependency paths across targets.

Run `cargo test --locked -p xtask --test workspace` to verify separate builds
with empty target directories and a locked dependency update in an isolated
fixture. The [Jellyfin reference check](../contracts/README.md) requires a
separate download.

## Database tests

Use a disposable PostgreSQL 19 cluster with UTF-8 encoding. Set `DATABASE_URL`
to its maintenance database with a role that can create and drop databases.
SQLx creates a separate database for each test. Never point this command at a
production cluster.

```sh
cargo test --locked -p gms-store -- --ignored
```

The regular workspace tests skip these cases. The PostgreSQL job in CI runs
them against a fresh service container.
