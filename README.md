<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Géhri Media Server

A cleanroom Rust media server for movies and TV series, targeting Jellyfin clients.

**In development.** GMS supports [local accounts and one-time activation](docs/development.md#account-activation), the [Quick Connect API](contracts/reference/accounts.md#quick-connect), library permissions, search and Direct Play for MP4 and MKV. Each user has separate favorites, watched status, next episodes and resume positions. Library setup requires the Rust API. Transcoding is not available yet.

[Radarr and Sonarr](docs/development.md#radarr-and-sonarr) can trigger catalog updates through their built-in Jellyfin connections. GMS also checks both services periodically. Registering a service and mapping its directories currently require the Rust API.

Administrators can [match unmanaged files](docs/development.md#identify-unmanaged-files) to existing catalog entries and review ambiguous matches.
GMS selects [translated titles and descriptions](docs/development.md#catalog-languages) per account. Each library has separate priorities for [posters and backdrops](docs/development.md#artwork). Provider imports currently require the Rust API.

Direct Play supports [external subtitles](docs/development.md#external-subtitles) and [embedded tracks](docs/development.md#embedded-subtitles) in MKV and MP4. [Bazarr](docs/development.md#bazarr) can notify GMS when subtitles change.

[Seerr](docs/development.md#seerr) can sign in and scan explicitly shared libraries. Its Jellyfin web links return 404 because GMS has no web player.

The [admin console](docs/development.md#browser-administration) shows active streams, library scans and scan reports. Manage users, invitations, devices, library access, language and [streaming limits](docs/development.md#streaming-limits) from the Users page.

The optional [Rust worker](docs/development.md#media-worker) can remux selected AVC and AAC tracks from MKV for [HLS playback](docs/development.md#hls-playback). It copies the compressed video and audio into fragmented MP4.

## Build and test

Install Git and [rustup](https://rustup.rs/). The repository pins the Rust toolchain.

```sh
cargo build --locked -p gms-server -p gms-transcoder
cargo test --workspace --locked
```

To [run locally](docs/development.md#run-the-server), set `DATABASE_URL` for an empty PostgreSQL 19 database and run `cargo run --locked -p gms-server`.

[Development](docs/development.md) · [Jellyfin API checks](contracts/README.md) · [Radarr and Sonarr schemas](contracts/arr.md) · [Media profiles](contracts/media/README.md) · [AGPL-3.0-or-later](LICENSE)
