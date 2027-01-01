<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Géhri Media Server

A cleanroom Rust media server for movies and TV series, targeting Jellyfin clients.

**In development.** Rust libraries inspect MP4 and MKV metadata and store accounts in PostgreSQL 19. The server and transcoder build independently. Playback is not available yet.

## Build and test

Install Git and [rustup](https://rustup.rs/). The repository pins the Rust toolchain.

```sh
cargo build --locked -p gms-server -p gms-transcoder
cargo test --workspace --locked
```

[Development](docs/development.md) · [Jellyfin API checks](contracts/README.md) · [Media profiles](contracts/media/README.md) · [AGPL-3.0-or-later](LICENSE)
