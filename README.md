<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Géhri Media Server

A cleanroom Rust media server for movies and TV series, targeting Jellyfin clients.

**In development.** GMS supports [local accounts and one-time activation](docs/development.md#account-activation), the [Quick Connect API](contracts/reference/accounts.md#quick-connect), library permissions, search, posters and Direct Play for MP4 and MKV. Each user has separate favorites, watched status, next episodes and resume positions. Library setup and poster imports require the Rust API. Transcoding is not available yet.

Radarr and Sonarr can [test a Jellyfin connection](contracts/arr.md#built-in-jellyfin-connection) with separate [API keys](docs/development.md#integration-keys). Catalog imports currently use the Rust API.

## Build and test

Install Git and [rustup](https://rustup.rs/). The repository pins the Rust toolchain.

```sh
cargo build --locked -p gms-server -p gms-transcoder
cargo test --workspace --locked
```

To [run locally](docs/development.md#run-the-server), set `DATABASE_URL` for an empty PostgreSQL 19 database and run `cargo run --locked -p gms-server`.

[Development](docs/development.md) · [Jellyfin API checks](contracts/README.md) · [Radarr and Sonarr schemas](contracts/arr.md) · [Media profiles](contracts/media/README.md) · [AGPL-3.0-or-later](LICENSE)
