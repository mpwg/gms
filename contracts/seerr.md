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

After adding inventory queries, both list calls returned 200. Seerr sent
a further `GET /Items` for each ID, asking for provider IDs, media sources,
dimensions, the HD flag and creation time. These requests first returned
403. GMS now checks the grants and active source links afresh on each
lookup. It omits ungranted, withdrawn and unknown IDs from both the page
and count. Seerr reached the seasons request, which still returned 401.
No direct Radarr or Sonarr connection was present in Seerr. The media
list was still empty after this run.

## Account image

In Jellyfin 12.4.0 an anonymous read by explicit ID returned 404 before
upload. An authenticated POST of a Base64-encoded 70-byte PNG returned
204. Anonymous GET and HEAD then returned 200 with the PNG type and
length, and the GET bytes matched. DELETE returned 204. A raw binary
upload failed with 500 in this reference. GMS rejects malformed Base64
with 400.

With no external address in Seerr, the second account initially had no
image. After an explicit upload and repeat sign-in, Seerr reused user 2,
issued anonymous HEAD and GET requests to `/UserImage` with the account
ID and recorded a version tag. The avatar proxy returned the original
70 bytes with HTTP 200. The account list contained just the owner and
this user.

## Full scan and key rotation

Seerr asked for the video sources of individual items, then for seasons
and episodes via `/Shows/{seriesId}/Seasons` and `/Shows/{seriesId}/Episodes`.
GMS now returns the video stream index, codec, dimensions and container
on requested sources. An application receives no filesystem path or
playback URL. Each season needs an available episode. A withdrawn source
stops contributing to the result.

The successful full job issued two library requests, four ID lookups,
one season query and one episode query. All eight returned 200. Seerr's
`GET /media` went from zero to four rows. They included the movie with
TMDB ID 9761 (status 5) and the show with TVDB ID 74372 (status 4,
one partially populated season). Two additional movies were synthetic
identity controls. Each item had a Jellyfin ID and no service ID.
Seerr's Radarr and Sonarr settings each contained zero entries.

Revoking the key returned 204. Starting the same job still returned 200,
but its first inventory request received 401 and the scan stopped.
A replacement credential initially had zero grants. After granting the
same two libraries and saving the new credential in Seerr, both library
selections were retained. All eight requests succeeded again. The same
four ID and status pairs came back. A repeat login returned user 2 and
the account list still contained exactly two users.

## Links and avatar proxy

Without an external URL the media list supplied the internal GMS origin.
With a separate test hostname set as the external origin, all four links
used that hostname. Both names resolved to the same isolated GMS service
in the test client. Every link had the form
`/web/index.html#!/details?id=<item>&context=home&serverId=<server>`.
The item and server IDs matched the test inventory and configured server.
Opening all four links in each configuration returned an empty HTTP 404
at `/web/index.html`, with no redirect. Neither the administration
interface nor a web player or app selector was reachable through them.

Seerr's avatar proxy returned the same byte-identical PNG with and without
the external address, including after credential rotation.

## Rendered movie page

After the two-account checks, a separate local test account signed in
through **Login with Jellyfin** on the unmodified Seerr 3.5.2 web page.
The avatar was a synthetic 48 by 48 PNG with a light diagonal cross on a
dark background. The account menu identified the new account.

Use the imported movie with TMDB ID 9761. Its details page showed
**Available**, **Play on Jellyfin** and an icon link. The browser could
not resolve the container hostname, so the two origins in this test
used different addresses of the same isolated GMS container. Both public
server information responses identified the same server.

With the external URL blank, all three controls opened the internal
address. With the second address configured, all three opened that
address. In both cases the cross was visible in the account menu button
and all three links used the same movie and server IDs. Each new tab
showed a browser error page. Independent GET requests to the two target
URLs returned empty 404 responses without a redirect. Neither action
opened a player, app chooser or administration page. The test account
signed out and the original connection settings were restored.

Native player acceptance is a separate check.

## Requests and playback permissions

The owner connected disposable Radarr 7.1.2.11103 and Sonarr 4.0.20.3014
instances with no indexers or download clients. Both settings read back
with `preventSearch=true` and `syncEnabled=false`. Account A had request
permission without automatic approval and a seven-day allowance of one
movie and one TV season. Account B had no request permission and could
only read the movie library in GMS.

Both accounts read the same first 128 bytes of an existing movie (206).
B's request for TMDB 10378 returned 403 and left the request list empty.
A requested that movie and season 1 of TMDB 1044 (TVDB 79257). Both
responses were 201 with pending status 1. Both remaining allowances
fell to zero. A further request for TMDB 45745 returned 403. The movie
still played for both accounts. Only A could read an episode. With B's
credentials even a known episode and source returned 404 on detail,
PlaybackInfo and stream requests.

Neither manager had the requested title before approval. The owner
approved each request once. Both replies returned 200 and status 2.
Radarr then listed exactly one matching movie and Sonarr exactly one
matching series. A repeat scan after import left both counts unchanged.
Neither manager reported a search command or a queued download.

## Independent incremental and full scans

A second fresh Seerr 3.5.2 instance connected to GMS with a separate
key and both libraries. Its Sonarr and Radarr settings were empty before
and after the comparison. Two baseline inventories agreed on four items
and contained neither requested title. The managers then imported one
synthetic MP4 for TMDB 10378 and one synthetic MKV for TVDB 79257,
season 1 episode 1. Both Jellyfin notifications returned 204. GMS found
one active file for each import.

The recently added job fetched both libraries via `/Items/Latest`.
The full scan used paged `/Items` requests for both. Each made six
additional item lookups, two season requests and two episode requests.
All returned 200. Comparing sorted provider IDs, Jellyfin IDs and status
values yielded the same six rows in both jobs. The only additions were
the movie (status 5) and the partially populated series (status 4).
All six rows carried a Jellyfin ID and none carried a manager service ID.

## Loss of the only file

Before removal, A downloaded both new files from GMS. Their complete
718,051 and 1,382,640 bytes matched the original test patterns. B could
read the first 128 movie bytes but received 404 for the new episode,
its PlaybackInfo and a direct range request using the known source.

Radarr removed only the disposable movie copy after a byte comparison
with the retained original. Its movie file list was empty. After the
204 notification the active source count in GMS fell to zero. Detail,
PlaybackInfo and the previously working stream returned 404 for A.
The last two responses had empty bodies.

The full Jellyfin job on the independent instance fetched only five
item details. Seerr still showed all six previous records unchanged.
Running its separate **Media Availability Sync** job changed just TMDB
10378 to status 7 and cleared the Jellyfin ID. The movie disappeared
from `GET /media?filter=available`. Both manager lists were still
empty. No Seerr record was manually deleted or edited.
