<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Seerr via the Jellyfin connection

## Test environment

An unmodified [Seerr 3.5.2](https://github.com/seerr-team/seerr/releases/tag/v3.5.2)
image (`ghcr.io/seerr-team/seerr:v3.5.2`, digest
`sha256:aadee014b40e28cf9aa4928bc9d1183a6eb08f8c44d543cddc9efdcb16549be2`)
started with a fresh SQLite database on Linux arm64. GMS 0.1.0 used
PostgreSQL 19.0, synthetic accounts, a movies library and a shows library.
No existing accounts or requests were imported. No production service
was connected. The [tagged API description](https://github.com/seerr-team/seerr/blob/v3.5.2/seerr-api.yml)
had SHA-256 `12a8cbd41d83be4a08a5d1c2fcc320899750daf6698d6aa4762e20e8c8d49b8f`.
Seerr paths below are relative to `/api/v1`.

## Connection and library selection

Follow the [setup steps](../docs/development.md#seerr). The first
`POST /auth/jellyfin` used an administrator, a bare host name, port,
transport flag and Jellyfin server type. It returned the owner (ID 1).
Seerr authenticated via `/Users/AuthenticateByName`, created a key with
`POST /Auth/Keys` and retrieved it with `GET /Auth/Keys`. The stored
credential matched that new key.

Before catalog grants, GMS returned 401 on `GET /Library/MediaFolders`.
Seerr's `POST /settings/jellyfin/library/sync` returned 404 and the
library list was empty. Jellyfin 12.4.0 returned a collection page to a
regular administrator and 403 to a non-administrator on this route.

After the change, GMS returned 403 for the new key until an administrator
granted it both libraries. A second sync returned 200 with one movie and
one show library. Both were initially disabled. Enabling each with
`PUT /settings/jellyfin/library/{libraryId}` and reading the list back
confirmed both selections. After `POST /settings/initialize`, a second
GMS account signed in without sending connection settings. Seerr created
user 2 with its own GMS user ID. No avatar was configured.

## Inventory

The full and recently added jobs needed a public anime mapping download
before contacting GMS on a fresh install. An isolated run with external
DNS disabled stopped before any inventory request. Allowing that public
metadata fetch reached `GET /Items` for the full scan and
`GET /Items/Latest` for recent additions. The initial responses were 403
and 401 respectively. A successful job launch alone does not demonstrate
a successful scan.
