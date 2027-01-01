<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Jellyfin API checks

The baseline pairs [Jellyfin 12.4](https://github.com/jellyfin/jellyfin/releases/tag/v12.4)
with [OpenAPI 12.4.0](https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json).
Each row in [jellyfin.tsv](jellyfin.tsv) maps one HTTP method and path template
to its operation ID, deprecation flag and owning [issue](https://github.com/mpwg/gms/issues/2).

## Verify the baseline

Run from the repository root. The downloaded specification stays in `target/`.

```sh
mkdir -p target/reference
curl -fsSL https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json -o target/reference/jellyfin-12.4.json
printf '%s  %s\n' 02a6064916b7e08f1f1d8d7ffc1fb1c7623df0e378729fcd7fd353766868036e target/reference/jellyfin-12.4.json | shasum -a 256 -c -
cargo run --locked -p xtask --bin inventory -- target/reference/jellyfin-12.4.json contracts/jellyfin.tsv > target/inventory.json
cargo test --locked -p xtask --test inventory -- --ignored
```

The reference test checks 364 operations on 294 paths, including 12 deprecated
operations, across 23 issues. Every operation starts untested. The inventory
tracks ownership. Compatibility requires observed behaviour on both servers.

The [isolated reference](reference/README.md) includes setup instructions,
generated test media and a sanitized recording of two accounts.
The [coverage report](coverage.md) distinguishes partial scenario evidence
from differences and untested operations, including methods on the same path.
The [Bazarr observations](bazarr.md) cover subtitle notifications through
the built-in Jellyfin connection.
The [client checks](clients.md) cover Quick Connect in Plezy and Seerr
and document the older paths requested by Plezy.

## Compare versions

1. Check the [latest stable release](https://github.com/jellyfin/jellyfin/releases/latest).
   Keep the previous specification and save the new one under a distinct filename.
2. Update the tab-separated mapping. Each method and path pair must have exactly
   one owner. When adding an issue, update the accepted issue numbers and the
   independent expectations in the reference test.
3. Pass the previous JSON file as a third argument to `inventory`. The output
   lists added and removed operations and changed fields under `changes`. Local
   schema references are followed. External references are never fetched.
4. [Compare recorded scenarios](scenarios/README.md) for permissions, status,
   headers, payloads and state changes against the unmodified server. Track
   WebSocket events, HLS segments, stream URLs and older client routes
   separately. Publish only sanitised synthetic fixtures.
