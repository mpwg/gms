<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Radarr and Sonarr API v3

The [Rust parsers](../crates/gms-arr/src) take JSON lists from one
instance at a time. The tests use synthetic responses based on the
published schemas.

| Service | API resources | OpenAPI SHA-256 |
| --- | --- | --- |
| [Radarr 7.1.2.11103](https://raw.githubusercontent.com/Radarr/Radarr/v7.1.2.11103/src/Radarr.Api.V3/openapi.json) | movie, moviefile | `7ca88794b1080e71ca0891b9ce109a2c829a699cc9596fa987493a473dd58196` |
| [Sonarr 4.0.20.3014](https://raw.githubusercontent.com/Sonarr/Sonarr/v4.0.20.3014/src/Sonarr.Api.V3/openapi.json) | series, episode, episodefile | `03108f7f6b20300b84af879392ac44947cd3d3c19c073184e5fbf94e127165f9` |

Use `cargo test --locked -p gms-arr` to replay the cases. A shared
episode file resolves by ID even when its filename names a different
episode. A title, a basename or an ID from a different instance cannot
establish file identity. Both path fields must agree when present.
The path of a file under a mapped directory must match a scanned
relative path under the corresponding GMS root.

Conflicting IDs, truncated input, positional records and unresolved
references invalidate the response. A service can indicate an absent
file with `hasFile: false` or a zero file ID. A valid subset can omit
whole items without leaving dangling references. Never infer removal
from an omitted row or from failure to fetch the next response.

These tests do not exercise a live connection. The built-in Jellyfin
connection tests, notifications and full refreshes still need separate
verification in both applications.
