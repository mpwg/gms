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

## Import into PostgreSQL

An administrator registers a service instance against one library and
explicitly maps each remote directory to a registered local root.
Overlapping mappings are rejected. The [store](../crates/gms-store/src/managed.rs)
applies the parsed response in one transaction. Each remote ID is scoped
to the instance and object type. A file without an exact match in a
completed scan stays unresolved. Repeating a notification preserves item,
edition and file IDs. A season is identified by its series and number.

GMS records Sonarr's positive `EpisodeResource.tvdbId` separately from
the series ID and Sonarr's internal episode number. Missing, null and
zero IDs provide no new evidence. They leave existing associations intact.
Within one Sonarr registration, assigning a different TheTVDB ID to an
episode or moving an ID to another episode aborts the import. A translation
cannot change the episode's position in Sonarr's season.

Run the [Radarr](../crates/gms-store/tests/managed.rs) and
[Sonarr](../crates/gms-store/tests/managed_shows.rs) tests against a
disposable PostgreSQL 19 cluster with `cargo test --locked -p gms-store
--test managed --test managed_shows -- --ignored`. They exercise imports
from synthetic response bodies. [HTTP tests](../apps/gms-server/tests/managed_playback.rs)
check the original bytes and ranges for two instances with identical
remote IDs and paths. A missing mapping leaves the catalog entry hidden.

A confirmed absence withdraws the link, even when another scan finds
the old file on disk. Existing playback history stays attached to its
original source. A new scanned identity starts a separate cut. An
administrator can call `managed::confirm_cut` to establish that the current
replacement has the same cut as an earlier file of the same item. A
replacement with its own playback history cannot be merged this way.
The [replacement tests](../crates/gms-store/tests/managed_replacement.rs)
check two different users' positions. The [withdrawal tests](../crates/gms-store/tests/managed_retirement.rs)
also cover an upgrade from schema 22 and late playback reports when two
episodes share a file.

## Built-in Jellyfin connection

Use the [reference setup](reference/README.md) with a separate Compose
project name and [the optional overlay](reference/arr.yaml). The overlay
adds unmodified LinuxServer.io packages for the two pinned releases and
keeps their data in disposable volumes on the internal reference network.
Use a private test key per application. Retrieve the built-in
`MediaBrowser` entry from `GET /api/v3/notification/schema` and set
the host, port and API key in its fields. Enable library updates.

On Linux arm64, both versions reported by `GET /api/v3/system/status`
matched the table. Against Jellyfin 12.4.0, sending that entry to
`POST /api/v3/notification/test?forceTest=true` produced 204 in Radarr
and 200 with an empty JSON array in Sonarr. Both returned 400 with a
validation error for `ApiKey` when supplied with an unrelated test key.

A separate disposable HTTP listener recorded the route and header names
using dummy keys. Each application sent `GET /System/Configuration` with
the MediaBrowser token in `Authorization` and a second
`X-MediaBrowser-Token` header. Neither sent a query key. A 404 response
failed both tests. Returning 200 and `{}` passed both. This identifies
the initial probe only. A successful connection test does not demonstrate
an import notification or a full refresh.

The same applications ran the test against GMS 0.1.0 built with Rust
1.101.0 on Linux arm64 and a private PostgreSQL 19.0 database. Each had
its own [API key](../docs/development.md#integration-keys). Results are
the responses from the applications' notification test endpoints.

| Action | Radarr | Sonarr |
| --- | --- | --- |
| Test with both keys active | 204 | 200, empty list |
| Restart GMS and send the same requests | 204 | 200, empty list |
| Revoke the Radarr key | 400, ApiKey | 200, empty list |
| Revoke the Sonarr key too | Already revoked | 400, ApiKey |

Both revocations returned 204. The same revocation sequence produced
the same results against Jellyfin 12.4.0. The GMS
[process tests](../apps/gms-server/tests/identity.rs) replay both headers,
reject conflicting credentials and check the server's own 401 after
revocation. The response exposes only the server name, language settings,
wizard completion and Quick Connect availability. The full reference
configuration schema is tracked in #97.

## Import and recovery

The same Linux arm64 releases used the [configured connections](../docs/development.md#radarr-and-sonarr)
against GMS 0.1.0 and PostgreSQL 19.0. Empty service instances retrieved
public movie and series metadata before moving to an isolated network.
All media came from the original Rust [test generators](reference/README.md).
Radarr and GMS shared a directory name. Sonarr saw a different path for
the same read-only GMS mount.

1. Enable the built-in connection on download, upgrade, rename and file
   deletion. Both `POST /api/v3/notification` calls returned 201.
   The initial full pull produced zero playable titles.
2. Use `ManualImport` in copy mode. Assign one MP4 to the movie and one
   MKV labelled S01E02 to episodes 2 and 3. Both commands returned 201
   and completed successfully. The notifications triggered scans without
   manual intervention. GMS served one movie and two distinct episodes
   sharing one source. Each full response (200) and range 1024–1535
   (206) matched the corresponding original byte for byte.
3. Replay each update twice. All four responses were 204. Item, edition
   and file IDs stayed unchanged. The service lookups each returned one
   title with its remote directory and provider ID.
4. Delete the movie file in Radarr. Radarr reported `hasFile: false`
   and `movieFileId: 0`. The catalog lost the movie and its old playback
   URL returned 404. Both episodes remained playable.
5. Disconnect Sonarr and trigger a refresh. Its scan generation and both
   episodes remained intact. Disconnect GMS during a second movie import
   to miss the notification. After reconnecting, request a full refresh
   with each service key. Both returned 204. Exactly one movie reappeared
   with the original item ID. The new Radarr file number referred to the
   same hard-linked bytes.
6. Mark episode 2 played and stop episode 3 at 16:00. Enable renaming in
   Sonarr and run `RenameFiles`. GMS retained both episode IDs and their
   separate states at the new S01E02-E03 path. Both still served the same
   original bytes and byte ranges.
7. Interrupt delivery during a later import of episode 5. Sonarr reported
   success. GMS still listed episodes 2, 3 and 4 after reconnecting.
   Two full refreshes each returned 204. Episode 5 appeared once with
   matching full and ranged bytes. The earlier IDs and positions survived.

In a separate observation with a disposable listener the applications
queried `GET /Items` with `Years`, `Fields=Path,ProviderIds`, `Recursive`
and `IncludeItemTypes`. A new title prompted `POST /Library/Media/Updated`.
The Sonarr payload included an `Updates` entry with `Path` and
`UpdateType=Created`. GMS treats paths in that request as hints to
refresh the registered instance. Only the API v3 response and an exact
match under an approved root can establish a file link.

The [HTTP tests](../apps/gms-server/tests/managed_notifications.rs)
exercise unknown and revoked keys, invalid updates, duplicate requests
and delayed or incomplete responses. The [store tests](../crates/gms-store/tests/managed_lookup.rs)
cover shared roots and rollback. `POST /Library/Refresh` and
`POST /Library/Media/Updated` currently require a configured application
key. Interactive session support is still outstanding.

## Resolution and cut changes

Generate three original MP4 files in a new directory. The [generator](../xtask/src/bin/editions.rs)
uses H.264 at one frame per second and mono AAC LC silence at 32 kHz.
The [tests](../xtask/tests/editions.rs) reconstruct the picture sequence
and check sample sizes, offsets and timing. These are identity and
playback tests. They do not measure real-time transcoding capacity.

```sh
cargo run --locked -p xtask --bin editions -- target/editions
```

In the same isolated Radarr and GMS setup, the first preview rejected
video-only material for missing audio. With digital silence, Radarr
accepted each file. The deliberately incorrect title and year of the
1080p file required explicit movie selection in Radarr. GMS retained
the managed movie's original ID and name throughout.

| Action | Observed video and duration | First account | Second account |
| --- | --- | --- | --- |
| Import `same-1080p.mp4` under the wrong name and stop each session | 1920×1080, 12:00 | 03:00 | 06:00 |
| Replace it with `same-2160p.mp4` | 3840×2160, 12:00 | No resume | No resume |
| Run Radarr's `RenameFiles` and confirm the same cut with `managed::confirm_cut` | 3840×2160, 12:00 | 03:00 | 06:00 |
| Replace it with `other-2160p.mp4`, which omits minutes 2 through 5 | 3840×2160, 08:00 | No resume | No resume |

Each import completed through Radarr's built-in connection. GMS served
the corresponding original file and range 1024–1535. The renamed file
kept its source ID. Previous source URLs returned 404 after replacement.
The [HTTP regression](../apps/gms-server/tests/managed_playback.rs)
also keeps the previous files on disk and verifies both positions
on return to the confirmed cut.

## Files outside the managed catalog

The [name parser](../crates/gms-arr/src/hints.rs) collects evidence from
each directory and filename using the [Jellyfin identifier conventions](https://jellyfin.org/docs/general/server/metadata/identifiers/).
GMS accepts positive 32-bit TMDB and TVDB IDs and IMDb title IDs with
`tt` and at least seven digits. It recognizes a title followed by a
parenthesized year from 1800 to 2099.

The [decision function](../crates/gms-arr/src/identify.rs) takes resolved
candidates. A managed association overrides weaker evidence. A manual
selection must name a candidate. Otherwise explicit IDs, NFO evidence
and Plex links must agree. Title and year serve as a fallback. Send
incomplete lookups to review, even if a title matches. Reassigning a file
does not authorize copying a user's watch history.

The [NFO parser](../crates/gms-arr/src/nfo.rs) accepts one UTF-8 document
of up to 1 MiB. It reads direct movie, TV show or episode fields using
the [Jellyfin NFO conventions](https://jellyfin.org/docs/general/server/metadata/nfo/).
Only the air date supplies an [episode's year](https://kodi.wiki/view/NFO_files/Episodes).
IDs inside actor details do not describe the item. Conflicting provider
IDs remain visible. Inconsistent titles or dates require review. The
reader rejects DTDs, external entities and multi-episode documents.
The [sidecar reader](../crates/gms-store/src/sidecars.rs) uses the media
root's no-follow file operations for the matching `.nfo`, optional
`movie.nfo` in a film folder and explicit `tvshow.nfo` in a series folder.
It limits bytes while reading. An unavailable directory is distinct
from an absent sidecar.

The [identification pass](../docs/development.md#identify-unmanaged-files)
checks each scanned file and its root before and after the NFO reads.
An episode can use a series ID from a directory or a `tvshow.nfo` in
the containing folder or its parent. A single S01E02-style marker then
selects the exact episode. Ranges and ambiguous markers cannot establish
a single episode from series evidence.

The [store tests](../crates/gms-store/tests/identification.rs) exercise
remakes, ambiguous titles, incomplete IDs, conflicting sidecars,
concurrent scans and a manual selection surviving a rescan. A newly
disputed automatic link is retired pending review. If Radarr or Sonarr
claims the file, the [takeover](../crates/gms-store/tests/identification_takeover.rs)
keeps playback history on the old item and preserves shared episodes.
After a managed withdrawal even a matching Plex hint cannot reactivate
the source. The [upgrade case](../crates/gms-store/tests/identification_upgrade.rs)
checks this for links withdrawn before schema 26.
