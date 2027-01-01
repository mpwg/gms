<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Géhri Media Server

A cleanroom Rust media server for movies and TV series, targeting Jellyfin clients.

**In development.** The server supports initial setup, local sign-in and device sessions. Rust libraries inspect MP4 and MKV metadata and store titles, editions and tracks in PostgreSQL. Playback is not available yet.

## Build and test

Install Git and [rustup](https://rustup.rs/). The repository pins the Rust toolchain.

```sh
cargo build --locked -p gms-server -p gms-transcoder
cargo test --workspace --locked
```

To [run locally](docs/development.md#run-the-server), set `DATABASE_URL` for an empty PostgreSQL 19 database and run `cargo run --locked -p gms-server`.

[Development](docs/development.md) · [Jellyfin API checks](contracts/README.md) · [Media profiles](contracts/media/README.md) · [AGPL-3.0-or-later](LICENSE)
