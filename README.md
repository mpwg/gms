<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Géhri Media Server

A cleanroom Rust media server for movies and TV series, targeting Jellyfin clients.

**In development.** GMS supports [local accounts](docs/development.md#account-changes), [one-time activation](docs/development.md#account-activation), [Quick Connect](contracts/reference/accounts.md#quick-connect) with optional [OpenID Connect approval](docs/openid-connect.md), library permissions and Direct Play for MP4 and MKV. Video transcoding is unavailable.

Users can [search and filter the catalog](docs/development.md#catalog-filters), [arrange library menus](contracts/reference/catalog.md#personal-library-menus) and [share video playlists](docs/development.md#collections-and-playlists). Favorites, ratings, watched status, next episodes and resume positions belong to each account. [Display preferences](contracts/reference/preferences.md) are saved per client and view.

[Radarr and Sonarr](docs/development.md#radarr-and-sonarr) can trigger catalog updates through their built-in Jellyfin connections. Register services and map directories with the Rust API. In **Server**, manage [integration keys](docs/development.md#integration-keys), check connections and schedule updates.

In [Libraries](docs/development.md#library-administration), change media directories, review assignment problems, rank providers and lock translations or artwork. Clients can request [resized posters and backdrops](docs/development.md#artwork) in PNG, JPEG or WebP. Creating libraries and importing provider data require the Rust API.

Direct Play supports [external subtitles](docs/development.md#external-subtitles), [embedded tracks](docs/development.md#embedded-subtitles), [timed WebVTT](docs/development.md#timed-subtitles) and [MKV fonts](docs/development.md#matroska-fonts). Administrators can [import subtitles and supply fallback fonts](docs/development.md#subtitle-management). [Bazarr](docs/development.md#bazarr) can notify GMS when subtitles change.

Clients can [control players and receive personal updates](docs/development.md#client-sessions). [SyncPlay](contracts/reference/accounts.md#syncplay-groups) shares a queue and playback clock across devices. Administrators can [name and revoke devices](docs/development.md#device-management) and manage [original file downloads](docs/development.md#original-file-downloads) per account. The Rust API can register [multi-file movies](docs/development.md#multi-file-movies).

[Plezy on Linux](contracts/clients.md) can sign in with Quick Connect, play original files and report progress. [Seerr](docs/development.md#seerr) can sign in and scan explicitly shared libraries. Its Jellyfin web links return 404 because GMS has no web player.

The [admin console](docs/development.md#browser-administration) shows streams, library scans and migration reports. Plex import is still in development. Manage users, invitations, devices, library access, language and [streaming limits](docs/development.md#streaming-limits) from the Users page.

The optional [Rust worker](docs/development.md#media-worker) can remux selected AVC and AAC tracks from MKV for [HLS playback](docs/development.md#hls-playback). It copies the compressed video and audio into fragmented MP4.

## Run and test

The [Docker Compose guide](docs/containers.md) starts GMS, the Rust worker and PostgreSQL with read-only media and a loopback port.

Install Git and [rustup](https://rustup.rs/). The repository pins the Rust toolchain.

```sh
cargo build --locked -p gms-server -p gms-transcoder
cargo test --workspace --locked
```

To [run locally](docs/development.md#run-the-server), set `DATABASE_URL` for an empty PostgreSQL 19 database and run `cargo run --locked -p gms-server`.

[Development](docs/development.md) · [Jellyfin API checks](contracts/README.md) · [Radarr and Sonarr schemas](contracts/arr.md) · [Media profiles](contracts/media/README.md) · [AGPL-3.0-or-later](LICENSE)
