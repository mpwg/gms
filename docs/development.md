<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Development

Build either program independently from the repository root.

```sh
cargo build --locked -p gms-server --bin gms-server
cargo build --locked -p gms-transcoder --bin gms-transcoder
```

Cargo places the binaries in `target/debug/` by default. Both share interface
types from `crates/gms-types`. Project checks live in `xtask`.

## Run the server

Set `DATABASE_URL` to a PostgreSQL 19 database owned by the application
role. Alternatively, set `DATABASE_URL_FILE` to a regular file containing
one UTF-8 PostgreSQL URL with an optional final LF or CRLF (8 KiB maximum).
Set only one of these variables. Both are forbidden on the worker.
See the [container guide](containers.md) for a private deployment.
Use UTF-8. GMS applies pending migrations at startup. The database
connection currently requires a local socket or a trusted private network.

```sh
cargo run --locked -p gms-server
curl -fsS http://127.0.0.1:8096/System/Info/Public
```

The server listens on `127.0.0.1:8096` by default. Keep setup local. The
first successful JSON POST to `/Startup/User` with `Name` and `Password`
claims the administrator account. POST to `/Startup/Complete` to finish.
The development server serves HTTP. The `GMS_LISTEN` override accepts an
IP address and port. The remote access preference does not change the
listener. A browser setup interface is still in development.

Use the [MediaBrowser header](https://gist.github.com/nielsvanvelzen/ea047d9028f676185832e51ffaf12a6f)
with a device ID. POST `Username` and `Pw` as JSON to
`/Users/AuthenticateByName`. Use the returned `AccessToken` as the
`Token` in the header to GET `/Users/Me` or POST `/Sessions/Logout`.
Keep credentials and tokens out of logs. A successful sign-in replaces
the previous token for that account and device. Other devices keep their
sessions. Tokens expire after 30 days. The reported API version identifies the
contract target. Full compatibility is still under test.

### Device management

Use an administrator API token to list active clients with `GET /Devices`.
Use an external device ID as the `id` query parameter on
`GET /Devices/Info` and `GET /Devices/Options`. POST
`{"CustomName":"Den"}` to the options URL to assign a display name or
`{}` to clear it. A name belongs to the external ID across sign-ins.
Options return 404 until first saved. Client names and versions on
pre-upgrade logins stay empty until the client signs in again.

`DELETE /Devices?id=...` revokes the API login. It preserves saved names,
playback history and browser sessions. If two accounts use the same
external ID, select the exact account and session under **Users** instead.
See the [reference comparison](../contracts/reference/accounts.md#device-management).

### Client sessions

`GET /Sessions` lists the current account's live API logins. Administrators
can see all accounts. Filter by `deviceId` or restrict results to a
positive number of `activeWithinSeconds`. Activity includes sign-in,
capability reports, viewing reports and playback check-ins. During playback, the list
includes the current source, position and client-reported state. GMS
uses the reader's preferred title language and omits the media path.

POST `/Sessions/Capabilities` with query parameters or send a JSON object
to `/Sessions/Capabilities/Full`. Omit `id` to replace the current login's
report. An explicit session ID must identify a live login on the same
account. GMS stores up to 64 KiB of normalized JSON per session. A
reported profile grants no permissions and cannot enable a server codec.
See the [two-device comparison](../contracts/reference/accounts.md#session-capabilities).

To receive commands, open `/socket` with the client's MediaBrowser
authorization header. Forward the WebSocket upgrade through the proxy.
Send `{"MessageType":"KeepAlive"}` every 60 seconds. The server closes
an idle connection after 90 seconds. A new connection on the same API
login replaces its predecessor. Run one GMS server for this feature.
The socket registry belongs to that process.

Signed-in devices on the same account receive
[personal updates](../contracts/reference/accounts.md#personal-change-notifications)
after favorite, rating and watched-state writes and when playback stops.
The update includes the item and its parent's current progress. GMS queues
only the item ID for this event and resolves permissions on delivery.
If the queue fills, these notifications can be missed. Refresh personal
state over HTTP when reconnecting.

Use the target's session ID for playback controls, general commands,
messages and system commands. Users can address their own sessions.
Administrators can also address other users. A 204 acknowledges receipt.
Commands for an offline device are never queued for reconnection.
The client must report playback changes. See the
[remote command comparison](../contracts/reference/accounts.md#remote-commands).

POST `/Sessions/{sessionId}/Playing` with `playCommand` and `itemIds`
to queue up to 256 titles. POST `/Sessions/{sessionId}/Viewing` with
`itemId`, `itemType` and `itemName` to ask the other device to display
details. Both accounts must have access to every requested title.
The receiving client reports the open title via `POST /Sessions/Viewing`
with `itemId`. Only a report sets `NowViewingItem`.

Administrators can add a viewer to a login via
`POST /Sessions/{sessionId}/User/{userId}`. Use DELETE on the same path
to remove them. Owners may remove viewers and viewers can leave.
The association grants no library or remote control rights. It does
not synchronize playback or copy the owner's viewing history.

For [SyncPlay groups](../contracts/reference/accounts.md#syncplay-groups),
set the account's `SyncPlayAccess` to `CreateAndJoinGroups` (the default),
`JoinGroups` or `None` with the user policy API. Each API login belongs
to at most one group. Groups live in memory on a single server until
the last participant leaves or the server restarts. Each member needs
access to every queued item. GMS checks those grants when processing
requests and again before sending playback data. Connect each player's
socket before joining, use the playlist occurrence ID from the latest
`PlayQueue` event when reporting readiness and wait for the shared
`Unpause` time. See the [clock and queue examples](../contracts/reference/accounts.md#queue-and-clock).

### Account directory

Use `GET /Users` or `GET /Users/{userId}` to read account profiles.
Administrators can see pending, active and disabled accounts. Other
users can read only their own profile. All GMS accounts are hidden
from the public sign-in list. See the [directory comparison](../contracts/reference/accounts.md#account-directory).

Administrators can POST to `/Users/{userId}/Policy` to change roles,
disable an account and replace its library grants. Disabling an account
revokes its sessions. Omit a setting to preserve it. `EnableAllFolders`
grants the libraries present at the time of the request. New libraries
need separate grants. Unknown restrictions return 400.

### Account changes

POST the profile from `GET /Users/Me` to `/Users` with an updated `Name`
or `Configuration`. For another account, administrators use
`GET /Users/{userId}` and `POST /Users?userId={userId}`. These operations
preserve the account ID, password and grants. Profile changes never
change permissions. The query and profile IDs must agree.

Use `POST /Users/Configuration` to replace only the account preferences.
Omitted fields resume their defaults. Set up to 256 IDs per view list
and 256 characters per text field. Use `OrderedViews` and `MyMediaExcludes`
for the [library menu](../contracts/reference/catalog.md#personal-library-menus).
`LatestItemsExcludes` filters libraries from the global recent list.
`HidePlayedInLatest` defaults to true. An explicit `isPlayed` filter
overrides that setting. Audio and subtitle preferences are reported
to clients. Selection still depends on the player and playback request.

To change a password, send `CurrentPw` and `NewPw` to
`POST /Users/Password` over HTTPS. This ends every other session and
invalidates any invitation. Administrators may set another user's
password with `?userId={userId}` and `NewPw`, ending all target sessions.
For a lost password use [account activation](#account-activation).

**Deleting an account removes its saved data.** Only administrators can
call `DELETE /Users/{userId}`, and only on another account. Disable the
account to preserve its history instead.

## Browser administration

Set `GMS_PUBLIC_ORIGIN=http://127.0.0.1:8096` for local development and
restart the server. After [initial setup](#run-the-server), open
`http://127.0.0.1:8096/admin` and sign in with a local administrator
account. The console renders HTML and CSS on the server.

On a private network, use the canonical HTTPS origin of a TLS proxy.
Preserve the public Host and the browser's Origin on form submissions.
GMS ignores forwarded headers. A missing public origin disables the console
and link issuance. HTTP is accepted only for an explicit loopback origin.

Sign-in sets an eight-hour browser cookie. API tokens and browser cookies
are separate. Sign out to end this browser session. Removing the administrator
role revokes all browser sessions for the account. Disabling the account
revokes client sessions as well.

Refresh Overview to see active playback slots and local scans started by
the configured library managers. A ready HLS remux is labelled separately
from Direct Play. The stream count includes all active slots. The list
shows up to 50. Scan reports show rejected container and skipped symlink
counts for up to 50 roots. Past reports remain visible after a clean scan.
Overview and Server check the configured worker over its private socket
with a 200 ms deadline. `GET /v1/health` confirms the worker identity and
protocol version. It starts no jobs and cannot confirm codec support or GPU
capacity. Video transcoding is unavailable in this build.

In **Server**, the video policy defaults to **Disabled**. Choosing
**Allow when available** saves permission for a compatible encoder.
This build always reports zero video encoding jobs available and never
offers video transcoding to clients. Direct Play and lossless HLS remuxing
are independent of this setting. The worker can be offline when saving.

For [OpenID Connect](openid-connect.md), **Server** can check provider
discovery and signing keys on demand. The worker refuses to start with
`GMS_OIDC_FILE`. Mount the client configuration only on the server.

**Migration** lists registered Plex sources. A trial request creates a
review with separate totals by account, library and category. Select a
category to inspect individual matches, exclusions and conflicts. Unknown
counts stay distinct from zero. A new trial invalidates older forms. After
reviewing a complete report, check the approval box to queue a single
final sync for that trial. Refreshing shows the durable request ID.
The [migration store](../crates/gms-store/src/migration.rs) accepts test
reports. There is no Plex connector or import worker yet. Queuing a
request does not change any accounts or media.

In **Users**, create a local account with a username. New users have no
library access or password. Open the account and choose **Create invitation**
to display a one-time link and its QR code. Replacing the invitation
invalidates the previous one. **Set password directly** also cancels the
invitation and revokes existing sessions. See [account activation](#account-activation).

Select **Grant access** or **Remove access** for each library. Administrators
have implicit access to all libraries. The current administrator cannot
demote their own account. **Revoke** ends one device session.

Enter a language tag such as `de-CH` or leave the field empty to follow the
library default. [Streaming limits](#streaming-limits) accept positive whole
numbers. Leave either field empty to remove that limit. The remote bitrate
is in bits per second per stream. Save each section separately.

## Integration keys

Set `GMS_KEY_FILE` to a private file containing exactly 32 random binary
bytes to enable API key management. Keep this file outside the repository,
mount it read-only and restrict it to the server user. Back it up separately
and pair it with the matching database backup. Every process using that
database needs the same file. Replacing the file does not rotate existing
keys. Restore the original file to recover access.

Open **Server → Integration keys** to issue a key. Copy the new key
before leaving the page. The console lists only application names,
numeric IDs and timestamps. Revoking a key by ID leaves other keys valid.

The Jellyfin API retains its separate key management contract.
An interactive administrator can create a key with
`POST /Auth/Keys?app=Radarr`, retrieve it from `GET /Auth/Keys` and revoke
it with `DELETE /Auth/Keys/{key}`. Use one key per integration. Use a
private connection with TLS outside loopback. Disable logging of these
paths, headers and response bodies at the reverse proxy. The Jellyfin
protocol places the secret in the deletion path. GMS sends `no-store`
on key management responses.

PostgreSQL holds a digest and authenticated ciphertext. The
[store](../crates/gms-store/src/api_keys.rs) uses RustCrypto
[XChaCha20Poly1305](https://docs.rs/chacha20poly1305/0.11.0/chacha20poly1305/)
with a fresh nonce and binds the ID, digest and app name to each record.
Without the file, administrators receive 503 on key management routes.
An application key can read the supported fields of
`GET /System/Configuration` for the [built-in connection tests](../contracts/arr.md#built-in-jellyfin-connection).
It grants no user session or key management rights.

## Seerr

1. Enable [key management](#integration-keys) and start Seerr with an
   empty database. Select the Jellyfin connection. Use a GMS administrator
   for the first sign-in. Seerr creates its own application key.
2. In an interactive GMS administrator session identify the new numeric
   `Id` in `GET /Auth/Keys`. Check the creation time and verify the
   credential privately if there are multiple candidates. Anyone creating
   a key can choose its name. List the library IDs with
   `GET /Library/MediaFolders`.
3. Send `PUT /Admin/Keys/{id}/Libraries` with `Content-Type: application/json`
   and a body such as `{"LibraryIds":["<movies-uuid>","<shows-uuid>"]}`.
   A 204 response confirms replacement of the entire selection. Read it
   back with GET on the same path. An empty array removes all grants.
   Revocation deletes the selection and a new key starts empty.
4. Sync the library list in Seerr and enable the desired libraries.
   This gives the application no access to playback or personal history.
   Users sign in with their own GMS credentials. Set request permissions
   and quotas in Seerr separately.
5. After removing a file, let GMS finish refreshing the library. Run
   both the full Jellyfin scan and **Media Availability Sync** in Seerr.
   In Seerr 3.5.2 the full scan alone left a removed movie available.

The inventory uses available files and unambiguous TMDB and TVDB IDs.
Existing files share the timestamp of migration 0031. Their original
import order is unknown. A rescan of the same file preserves this time.
For a replacement key grant the same libraries again and save the new
credential in Seerr before scanning. A completed job can retain old
results if an individual lookup fails. Check the media list and scan
errors. Seerr generates links to Jellyfin Web even without an external
address. GMS returns 404 on that path. Use a client for playback.
See the [integration checks](../contracts/seerr.md) for the observed
behaviour and limitations.

## Account images

Only upload images intended for public display. Anyone who knows the
account UUID can fetch the **original file**, including any metadata,
without signing in. Seerr can serve a cached copy. GMS hides the image
when the account is disabled.

Use an authenticated `POST /UserImage` with `Content-Type: image/png` or
`image/jpeg` and the Base64 text of the image as the request body. The
decoded limit is 8 MiB. GMS checks framing and type without decoding
pixels. Use `DELETE /UserImage` to remove it. Administrators can select
another enabled account with `?userId=<uuid>`. GET and HEAD require this
parameter and support the original format only.

## Radarr and Sonarr

1. Register a movies or shows library and its [media roots](#media-roots).
   As an enabled administrator, call [`managed::register`](../crates/gms-store/src/managed.rs)
   once per service instance. Use `managed::map_root` for each pair of
   remote directory and GMS root, even if both paths are identical.
2. Set `GMS_KEY_FILE` and create a separate [GMS key](#integration-keys)
   for each service. In that service's built-in Emby / Jellyfin connection,
   enter the GMS address and token. Enable library updates on import,
   upgrade, rename and file deletion. Save the numeric key ID for step 4.
3. For the reverse direction, mount the service's own API key as a
   private read-only text file inside GMS. The client sends it in
   `X-Api-Key`. Use a dedicated, isolated network. The client currently
   uses plain HTTP and accepts only loopback, private IPv4 or unique
   local IPv6 addresses. It rejects redirects.
4. Set `GMS_MANAGERS_FILE` to a trusted, read-only JSON file containing
   one entry per instance. Replace the example IDs with the registration
   UUID, enabled administrator UUID and numeric GMS key ID. Restart GMS
   after editing the file or replacing a service key.

```json
[
  {
    "instance": "00000000-0000-4000-8000-000000000001",
    "operator": "00000000-0000-4000-8000-000000000002",
    "keyId": 1,
    "origin": "http://radarr:7878",
    "apiKeyFile": "/run/secrets/radarr"
  }
]
```

For Sonarr use a separate entry with its own instance, key ID, key file
and origin, for example `http://sonarr:8989`. Under **Server**, choose
**Test connection** for each instance. GMS checks the product name at
`GET /api/v3/system/status`. Results stay in memory until restart.
Opening the page never contacts the managers. The check does not scan
media. Verify an [import](../contracts/arr.md#import-and-recovery)
separately.

GMS reads each instance on startup and after 15 idle minutes by default.
Under **Automatic refresh**, choose 1 to 1440 minutes or leave the field
empty to disable both startup and periodic checks. GMS rereads the schedule
every 15 seconds. The interval starts when the last refresh finishes. A
failed settings read keeps the previous schedule, or the default if no
read has succeeded yet. Authenticated notifications and manual refreshes
remain active regardless of the schedule. Multiple notifications during one
refresh queue at most one more run. A 204 acknowledges the request.
The [client](../apps/gms-server/src/manager_client.rs) allows 10 seconds
per request, 15 minutes per fetch and 64 MiB across response bodies.

The GMS key grants access to the configured instance's title lookup and
refresh routes. Revoking it disables new inbound requests. To stop
periodic reads as well, remove the entry and restart GMS.

### Bazarr

Create a separate GMS key for Bazarr. Add its numeric ID to
`"subtitleKeyIds": [7]` in each manager entry whose library Bazarr
should see, then restart GMS. Use the actual token in Bazarr's built-in
Jellyfin connection. Do not reuse a Sonarr or Radarr key. Omitting
`subtitleKeyIds` grants no subtitle client access to that instance.

The connection test uses `GET /System/Info`. Library selection uses
`GET /Library/VirtualFolders` and returns only the assigned movie and
series libraries, without local paths. For user sessions, this is an
administrator route. Revoking the token takes effect on the next request.

Select the libraries in Bazarr and enable their refresh switches. Give
Bazarr write access to the subtitle directories. Keep GMS mounts read-only.
Configure path mappings in Bazarr if it sees different paths from the
managers. Use distinct title directories across the configured instances.

- Use **Immediate** to recheck one mapped movie or episode. The key can
  read title directories in the manager's namespace and provider IDs.
- **Async** sends directory changes. For a series, GMS checks the files
  of that series. Each request accepts up to 128 changes. Each instance
  queues up to 16 batches, including library refreshes.
- If an update was missed, request a subtitle check for every mapped file
  in the selected library with `POST /Items/{libraryId}/Refresh` using
  the Bazarr key. A 204 acknowledges the queued check. Playback also
  [discovers current subtitles](#external-subtitles) on demand.

See the [Bazarr checks](../contracts/bazarr.md) for directory matching,
fallback behavior and limits of the observed client version.

## Account activation

Use an administrator's MediaBrowser header for the following POST requests.

1. Send `{"Name":"Lee"}` as JSON to `/Users/New`. Save the returned `Id`.
   The new user has no library access. Omit `Password` or send `null` to
   defer sign-in until activation. An explicit password must be nonempty.
2. To let the user choose a password, POST to
   `/Admin/Users/{userId}/Activation`. The HTML response displays a link
   and a QR code for the same one-time grant. Deliver either privately.
   The browser form requires the same new password twice. Success ends
   the flow without starting a session. Sign in through the media client.
3. For direct assignment, POST matching `password` and `confirm` fields
   to `/Admin/Users/{userId}/Password` as
   `application/x-www-form-urlencoded`. Success returns 204.

Set `GMS_PUBLIC_ORIGIN` before starting the server to enable link issuance.
Use a canonical HTTPS origin such as `https://media.example.test` with
no path, credentials or query. Use a trusted TLS endpoint for the server.
Loopback HTTP such as `http://127.0.0.1:8096` is available for local
development. A phone cannot reach another device's loopback address.
Without an origin, issuance returns 503 and direct assignment still works.

Keep URLs under `/activate/` out of proxy logs and support reports. Links
expire after 30 minutes. Reading a link leaves it valid. Issuing another
link or disabling the account invalidates it. Setting a password revokes
all sessions and outstanding links for that account.

## Local and CI checks

Git, rustup and a native linker are required. The binary inspection step uses
`readelf` on Linux or `otool` on macOS. Run the same command as
[GitHub Actions](../.github/workflows/rust.yml) before pushing.

```sh
cargo run --locked -p xtask --bin verify
```

The check stops at the first failing step. It covers formatting, file headers,
dependency policy, Clippy, tests, documentation and both release builds. The
release check reads build-script link directives and direct runtime dependencies.
Dynamically loaded plugins and shipped container contents need separate checks.

On macOS, SQLx uses `whoami` to obtain the default PostgreSQL username.
Its Apple bindings link SystemConfiguration and CoreFoundation. The Rust
`libc` crate also links the system iconv library on this platform. The
checker accepts these exact system paths for the server only. Inspect the
dependency chain with `cargo tree -i objc2-system-configuration` and the
release binary with `otool -L target/release/gms-server`. The worker
also uses the `libc` bindings through Tokio and rustix. It imports no
iconv functions. The macOS worker build drops unused dynamic libraries,
and `otool -L target/release/gms-transcoder` must only list libSystem.

## Focused checks

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo doc --workspace --locked --no-deps
cargo run --locked -p xtask --bin license
cargo run --locked -p xtask --bin dependencies > target/dependencies.json
```

The licence checker reads tracked and untracked files that Git does not ignore.
The dependency report lists enabled packages, features, build scripts, licences,
inactive optional dependencies and dependency paths across targets.

To check a runtime inventory alongside the Cargo graph, run
`cargo run --locked -p xtask --bin dependencies -- --runtime target/runtime.json`.
Collect exact library paths and versions from the running processes and
the shipped image separately. The following synthetic example records a
host driver interface that was loaded but absent from the image.

```json
{
  "loaded": [{"name":"/usr/lib/libvulkan.so.1","version":"1.4.0"}],
  "shipped": [],
  "boundaries": [
    {"name":"/usr/lib/libvulkan.so.1","version":"1.4.0",
     "kind":"driver","purpose":"GPU device discovery"}
  ]
}
```

Each reviewed `system` or `driver` entry needs a purpose and an exact
path and version match. Known forbidden codec and tool names, unmatched
reviews and unreviewed libraries fail the check. The tool classifies the
supplied names. It cannot verify the completeness of an inventory, find
renamed or statically linked code, or validate the stated purpose.
Inspect build scripts, source, licences and executed paths separately.
Runtime entries never establish codec support.

Run `cargo test --locked -p xtask --test workspace` to verify separate builds
with empty target directories and a locked dependency update in an isolated
fixture. The [Jellyfin reference check](../contracts/README.md) requires a
separate download.

## Database access

The [store](../crates/gms-store/src) uses SQLx with PostgreSQL migrations.
Named Rust structs map results by column name. Shared SQL functions apply
library permissions before filtering and pagination. For example, catalog
search and Next Up both read `gms_catalog_entries`. The session code locks
the current account and device while replacing a token. The PostgreSQL
tests cover the resulting behaviour across concurrent connections.

The [catalog query](../crates/gms-store/src/browse.rs) binds each filter
next to its predicate with [SQLx QueryBuilder](https://docs.rs/sqlx/latest/sqlx/struct.QueryBuilder.html).
Only fixed SQL fragments go into `push`. Request values go into
`push_bind`. Parent, series and season IDs all have the same SQL type.
The [store tests](../crates/gms-store/tests/browse.rs) vary each ID
independently to catch a swapped binding. The query checks and row
decoding run against PostgreSQL. Building GMS requires no live database.

For reports that address another device, the [store](../crates/gms-store/src/active_sessions.rs)
locks the two logins in ID order and checks both expiry times after
acquiring the locks. The [concurrency tests](../crates/gms-store/tests/active_sessions.rs)
hold the second login until the first expires. This is one reason to
keep transaction boundaries and lock ordering explicit in SQL.

## Database tests

Use a disposable PostgreSQL 19 cluster with UTF-8 encoding. Set `DATABASE_URL`
to its maintenance database with a role that can create and drop databases.
SQLx creates a separate database for each test. Never point this command at a
production cluster.

```sh
cargo test --locked -p gms-store -p gms-server -- --ignored
```

The regular workspace tests skip these cases. The PostgreSQL job in CI runs
them against a fresh service container.

## Catalog filters

On the next manager refresh, movie and series records pick up the optional
`sortTitle` and `genres` fields alongside the year. A new complete snapshot
replaces these values. Use `/Items?IncludeItemTypes=Movie&Genres=Drama&Years=2025`
to combine filters. Separate genres with a pipe (`%7C` in a URL) and years
with commas. A title must match at least one requested value in each group.

Use `SortBy=SortName&SortOrder=Ascending` or `Descending`. Movie and series
names follow the observed English sorting rules. For example, Moon 7 sorts
before Moon 11. Seasons and episodes sort by number. An item detail includes
its sort key and genres. Request `Fields=SortName,Genres` to see them in an
item list. The [reference cases](../contracts/reference/catalog.md#combined-filters)
cover list totals, page contents and current library grants.

Use `/Items/Counts` for visible totals and `/Items/{itemId}/Ancestors`
for parent folders. `/Items/Latest` returns the 20 most recent imports by
default. Set `groupItems=false` to keep episodes separate. The limit
applies before grouping. The Seerr application key keeps its own inventory
permissions and never receives personal state.

For filter choices use `/Items/Filters?parentId={libraryId}` or
`/Items/Filters2`. Set `recursive=true` on the second endpoint to include
the language codes of scanned audio and subtitle tracks. Browse
`/Genres` and `/Years` or request a named folder such as `/Genres/Drama`.
Pass genre IDs from either list of genres to `/Items?genreIds={id}`.
Separate multiple IDs with commas. A title must also match any independent
genre name or year filter.
The [comparison notes](../contracts/reference/catalog.md#filter-choices-and-virtual-folders)
list the supported fields and known differences.

## Collections and playlists

Administrators can create collections of movies and series through
`POST /Collections`. Use the new ID as `parentId` in `GET /Items`.
Adding a title twice keeps one membership. Removing a member leaves
its catalog record and media files untouched.

Users can create playlists with `POST /Playlists`, read their contents
through `GET /Playlists/{playlistId}/Items` and grant read or edit access.
Playlists allow duplicates. Only the owner can change a playlist's name,
public visibility or shares. An editor can rearrange the titles they
can see. A share does not give access to a library. See the
[API checks](../contracts/reference/lists.md) for examples and differences.

## Library administration

Open **Libraries** and select an existing library. **Review assignments**
lists stored assignment issues, including conflicts between Plex hints
and active Radarr or Sonarr links. It does not scan directories, import
new evidence or reassign a file. See [matching](#identify-unmanaged-files).

Set `GMS_LIBRARY_ROOT` to an absolute, normalized directory to allow changes
to existing [media roots](#media-roots). A configured worker supplies
`GMS_MEDIA_ROOT` as the default boundary. An explicit library boundary must
be equal to or inside that directory. With neither variable, paths are
read-only in the console. Keep media mounted read-only in all cases.

The directory must exist and must not overlap any other registered root.
The form includes the current scan generation. A concurrent change or scan
requires a fresh form. Changing a directory hides the old files until the
next scan. Renaming a physical directory retains file identity. Switching
to another directory requires new assignments even for identical filenames.

Save [text](#catalog-languages) and [image](#artwork) settings separately.
Choose each provider at most once per list and put unused positions last.
**Edit titles** opens the selected language without substituting a fallback
translation. Save a text correction to lock just that field in that language.
Lock the displayed poster or backdrop to keep that selection across provider
updates. Unlock it to restore automatic selection. Reload if an image has
changed since the page opened.

## Media roots

The Unix file reader accepts absolute physical directories with no symlink
components. Each lookup opens the path relative to the preceding directory
descriptor. Scans ignore special files and extensions other than MP4
and MKV. The catalog scan skips symlinks and malformed or over-budget
containers. A database row per root in `scan_incidents` records the most
recent scan that skipped these entries, with separate counts for links
and containers. A filesystem read error or scan-wide limit aborts the
scan and preserves both the previous catalog and the incident record.
Use `library_scan::scan_library` to refresh each root in one library.
An unreachable root gets its own status. Other roots can still finish.

The scanner compares the root's device and inode before publishing
changes. A different mount or a concurrent scan leaves the previous
catalog intact. File identity uses device, inode, length and modification
time. Unique matches retain edition links across renames. Replacements
and ambiguous moves remain unassigned until reviewed. A scan does not
identify titles from filenames.

PostgreSQL requires all four file identity fields together. Upgrading
an older database keeps incomplete records and their edition links
unavailable for review. Scan again to identify the files on disk.
Check the matches before assigning them to the existing editions.

Run `cargo test --locked -p gms-files` for repeated scans, symlink checks,
file replacement and resource limits.

## Identify unmanaged files

Scan a root and populate its library with candidate titles, provider IDs
or premiere dates. To record a previous match from a Plex importer, call
`identification::record_plex` with the administrator, scanned file and
catalog item IDs. This records evidence only. A complete Plex migration
is still in development.

Use an administrator session and send JSON to `POST /Admin/Identification`.
Start with `{}`. GMS checks 25 files by default. For subsequent pages,
pass the previous `Next` UUID as `After`. Stop at a null `Next`. Each
request accepts a `Limit` from 1 to 100 and applies each match separately.
Files previously claimed by Radarr or Sonarr and other hand-linked
editions are excluded.

- `Assigned` returns the item and edition IDs with the deciding evidence.
- `Review` includes the relative path, reason and any candidate hints.
  Correct incomplete IDs or unreadable NFOs and retry. To confirm a
  current candidate, send `{"ItemId":"<candidate UUID>"}` to
  `POST /Admin/Files/{fileId}/Confirm`. Use the `FileId` from the row.
  A changed file or concurrent update can return 409. Rescan and review
  the new evidence before trying again.
- `Managed` means a service claimed the file during review. `Failed`
  indicates that the file could not be processed on this pass.

The [matching rules](../contracts/arr.md#files-outside-the-managed-catalog)
apply within one library. These are GMS administration endpoints. They
require an interactive session and do not accept manager keys.

## Catalog languages

Set the language and provider order for one library as an administrator.
Send this JSON to `POST /Admin/Libraries/{libraryId}/TextPolicy`.

```json
{
  "DefaultLanguage": "de",
  "Fallbacks": ["en"],
  "Providers": ["tmdb", "tvdb"]
}
```

An authenticated viewer can send `{"Language":"fr"}` to
`POST /Gms/Preferences/MetadataLanguage` for their own account.
Use `{"Language":null}` to restore the library default. Language tags
are case-insensitive. Configure regional variants such as `de-CH`
explicitly. A viewer with a preference starts with that language.
The library's ordered fallbacks apply to each field individually.
Without a library policy, the server's metadata language is the default.

The [text store](../crates/gms-store/src/metadata.rs) accepts translations
for an existing item ID through `metadata::ingest`. A partial update
retains fields absent from that response. At each language, a manual
correction takes precedence, followed by providers in the configured
order. Without a translated title, the original catalog name remains.
Search, parent titles and episode names use the viewer's selection.
The [sort key](#catalog-filters) falls back to that title when a manager
has not supplied a sort title. A translation cannot move an episode or
assign its number.

An administrator can inspect the selected fields, their source and
update time with `GET /Admin/Items/{itemId}/Text`. To lock a field in
one language, POST to the same path with
`{"Language":"de","Field":"Title","Value":"Die Insel"}`.
The supported field names are `Title`, `OriginalTitle`, `Overview` and
`Tagline`. POST the same language and field without a value to
`/Admin/Items/{itemId}/Text/Unlock` to reveal the latest imported text.
These settings endpoints are specific to GMS.

For Jellyfin clients, item details include the available text. List
requests can select `Fields=Overview,OriginalTitle,Taglines,SortName,Genres`.
The [catalog tests](../apps/gms-server/tests/metadata.rs) use synthetic
provider inputs. The [refresh API](../apps/gms-server/src/providers.rs)
accepts a Rust transport for TMDB v3 movie and series translations, and
TheTVDB v4 movie, series and episode translations. It reads a unique
provider ID, releases the database lock for the request, then checks
the current administrator and ID again on import. TheTVDB language codes
come from `/languages`. TMDB translations keep regional variants. Only
fields that agree across regions supply a language-wide fallback.
Automatic provider downloads are still in development.

## Artwork

Authenticated clients can GET or HEAD `/Items/{itemId}/Images/Primary`
or `/Items/{itemId}/Images/Backdrop`, optionally with index `/0`. GMS
checks library access and file availability on every read. By default GET
returns the original bytes. HEAD returns the same type and length without
a body.

Use `maxWidth` and `maxHeight` to fit a box without enlarging the source.
Supplying both `width` and `height` can change the aspect ratio. Request
`format=Png`, `format=Jpg` or `format=Webp`. JPEG quality defaults to 90.
The server runs up to two image conversions at once and accepts sources
up to 12 million pixels for conversion. It reserves decoded pixels from
a 128 MiB decoder budget. Scaling, encoding and internal buffers require
additional memory. Originals need no conversion.

`GET /Items/{itemId}/Images` lists the selected images with their tags,
width, height and size in bytes. An available item without images returns
an empty array. An inaccessible item returns 404.

Administrators can POST Base64 text with the original `image/png` or
`image/jpeg` content type to either image URL. A manual selection takes
priority over provider images. DELETE removes the manual selection and
restores the highest ranked provider image if one is available. The
[comparison notes](../contracts/reference/artwork.md) cover differences
from Jellyfin.

The [artwork API](../crates/gms-store/src/artwork.rs) accepts PNG and
JPEG images up to 8 MiB and 8192 pixels per axis. It checks headers and
framing without decoding pixels or verifying checksums. Trusted importers
call `artwork::ingest` with the item, type, provider, asset ID and bytes.
An invalid replacement leaves the stored image intact. Automatic image
downloads are still in development. The [provider tests](../apps/gms-server/tests/posters.rs)
supply synthetic movie responses through the same Rust transport interface
used for translations. The image refresh selects one original for a
specific type. It prefers the requested language, then a neutral image,
then provider order. A failed request never clears an existing selection.

GMS stores each provider's latest image and the manual selection in
separate PostgreSQL rows. Changing a backdrop leaves the poster tag
unchanged. A manual selection takes precedence over every provider
until an administrator unlocks that image type. Existing local posters
retain their data and tags as manual selections on upgrade.

Administrators can change the image priority with
`POST /Admin/Libraries/{libraryId}/ArtworkPolicy` and a JSON object such
as `{"Providers":["fanart","tvdb","tmdb"]}`. Supply a nonempty list of
distinct providers. The default order is TMDB, TheTVDB, then Fanart.tv.

Use `GET /Admin/Items/{itemId}/Artwork/{imageType}` to inspect the tag,
source, asset identifier, timestamp and lock status for `Primary` or
`Backdrop`. To lock a selection, POST the image bytes to the same URL
with `Content-Type: image/png` or `Content-Type: image/jpeg`. To return
to the current provider image, append `/Unlock` and send an empty POST.
These administration routes are specific to GMS.

## Episodes

`/Shows/NextUp` selects one episode per started series for the current
account. An explicit `seriesId` can start an unwatched series.
`/Shows/Upcoming` lists available episodes with a future premiere in
chronological order. Dates come from `premieres` in PostgreSQL. There
is no automatic schedule import yet. Both endpoints apply library grants
before pagination. Setting `enableImages=false` or `imageTypeLimit=0`
omits artwork tags. Use `enableImageTypes=Primary,Backdrop` to select
both types or just one name to limit the response.

## External subtitles

Put subtitles beside the video with the same case-sensitive filename
stem. For `River.mkv`, examples are `River.de.default.forced.srt`,
`River.en.sdh.ass`, `River.vtt` and `River.sup`. Language codes and
flags follow the [Jellyfin naming conventions](https://jellyfin.org/docs/general/server/media/movies/#external-subtitles-and-audio-tracks).
GMS skips free-form names, links, special files and ambiguous matches.
Keep editions with identical stems in separate directories.

`PlaybackInfo` discovers matching files on each request. Use the
advertised `DeliveryUrl` with an authenticated GET or HEAD. The server
checks the library grant, video identity and current subtitle file again
on each request. It stores a stable index for each filename and source.
A deleted track's URL cannot resolve to a newly added language. Replacing
the same file updates the bytes without a rescan or a new URL.

GMS serves the complete original file. It accepts nonempty UTF-8 text
up to 8 MiB and checks the segment framing of PGS files up to 64 MiB.
Listings allow up to 16,384 directory entries, 64 candidates and 128 MiB
of subtitle data. If a listing fails, the video remains playable.
Use [timed subtitles](#timed-subtitles) for a WebVTT rendition of a text track.

## Embedded subtitles

Use the track's `DeliveryUrl` from `PlaybackInfo` to download a supported
subtitle with GET or check its length with HEAD. Embedded tracks keep
`IsExternal=false` even when available for separate download. The stream
index identifies one track in one source. The language and the forced
and default flags come from the container when available.

| Container | Embedded track | Download |
| --- | --- | --- |
| Matroska | `S_TEXT/UTF8` | SRT |
| Matroska | `S_TEXT/ASS` | ASS |
| Matroska | `S_TEXT/WEBVTT` | WebVTT |
| Matroska | `S_HDMV/PGS` | SUP |
| MP4 | `wvtt` | WebVTT |

GMS checks the layout before offering a download. It reads the selected
subtitle packets on demand and returns no partial subtitles on failure.
Matroska requires known cluster sizes, uncompressed, unlaced subtitle
packets and a unit track timestamp scale. MP4 requires local samples,
an unfragmented file and a subtitle track without an edit list or
composition offsets. Text output is limited to 8 MiB and SUP to 64 MiB.
Direct Play still serves the original video with all its tracks.

## Timed subtitles

Use the item, source and index from a subtitle's `DeliveryUrl`. Request
`Stream.vtt` to convert SubRip or plain ASS v4+ dialogue to WebVTT.
To start five seconds into the track, use `50000000/Stream.vtt` or
`Stream.vtt?startPositionTicks=50000000`. Times use 100 ns ticks. Use
`endPositionTicks` for the inclusive upper bound and `copyTimestamps=true`
to keep times on the original timeline. Native SRT and ASS requests
return the complete track. WebVTT without timing options preserves
the original bytes. Conversion omits ASS styles and positions and
rejects drawings and bitmap tracks. It does not burn captions into video.

For a segmented text track, replace the last component of the URL with
`subtitles.m3u8?segmentLength=5`. Send the same authorization header
on the manifest and each segment. GMS does not put session tokens in
playlist URLs. Choose a positive segment length in seconds that produces
at most 16,384 segments. See [time and format comparisons](../contracts/reference/playback.md#subtitle-timing).

## Matroska fonts

Read `MediaAttachments` on the selected source. For each advertised
font, use an authenticated GET or HEAD on
`/Videos/{itemId}/{mediaSourceId}/Attachments/{index}`. The attachment
index counts embedded streams and earlier attachments. Never derive it
from the number of subtitles on screen.

GMS checks the filename, MIME type and signature for TrueType and
OpenType. It returns the original font bytes without interpreting font
tables. An entry must be 12 bytes to 16 MiB. GMS inspects up to 128
attachments and ignores unsupported entries. Missing or damaged font
metadata does not block Direct Play. See the [attachment comparison](../contracts/reference/playback.md#matroska-attachments).

## Subtitle management

Administrators can add a track with `POST /Videos/{itemId}/Subtitles`.
Send JSON containing `Language`, `Format`, `IsForced`, `IsHearingImpaired`
and `Data`. Encode up to 8 MiB of UTF-8 SRT, WebVTT or plain ASS dialogue
as Base64. Use `srt`, `vtt` or `ass` for the format. The movie or episode
must have one unambiguous primary source. GMS verifies the file and
its edition before saving the track in PostgreSQL.

Read the new index from `PlaybackInfo`. Administrators can remove an
import with `DELETE /Videos/{itemId}/Subtitles/{index}`. GMS never edits
the video or its siblings. Each file can retain 64 imports, including
tracks hidden after a reassignment. Migration 0058 reserves indices
from 1073741824 for imports. It stops if an existing sibling index is
already in that range.

Two optional server settings take absolute paths to read-only mounts.
Use real directories and regular files without symbolic or hard links.

- Set `GMS_SUBTITLE_ARCHIVE` to search a separate share. Store files as
  `{itemId}/{mediaSourceId}/ita.srt` under that directory. Use lowercase
  IDs without hyphens, a three-letter language code and a supported
  extension. Search, preview and import through the [subtitle API](../contracts/reference/playback.md#subtitle-management).
  Repeat the search after a change. The archive supplies no video
  hashes, so a perfect-match search returns no candidates.
- Set `GMS_FALLBACK_FONT_DIR` to share TrueType and OpenType fonts with
  all authenticated users. GMS loads the top directory at startup.
  Restart to refresh it. The [font checks](#matroska-fonts) apply.
  An unreadable directory, an I/O failure or more than 4,096 entries,
  64 accepted fonts or 32 MiB of font data prevents startup.

## Streaming limits

Use an administrator session to GET or PUT
`/Admin/Users/{userId}/StreamingLimits`. Supply both values on every
PUT. Use a positive integer or `null` to remove that particular limit.

```json
{"MaxStreams":2,"RemoteBitrate":20000000}
```

`MaxStreams` counts active playbacks across all devices and access routes.
`RemoteBitrate` limits each remote stream in bits per second. GMS treats
all connections as remote by default, including loopback. Set
`GMS_HOME_NETWORKS` to a comma-separated list of directly connected
private or loopback CIDRs, for example `192.168.10.0/24,10.1.2.0/24`.
Use network addresses with no host bits set. The server rejects ranges
that overlap Tailscale addresses. It uses the TCP peer and ignores
forwarding headers. Keep proxies and gateways that also forward remote
requests outside these ranges.

PlaybackInfo applies the lowest positive limit from the account, query
and request body (`MaxStreamingBitrate`). Client limits also apply at
home. GMS rounds each file's average bitrate up to the next whole bit
per second. With a limit, an unknown duration or excessive rate rules
out that file. If no file qualifies, PlaybackInfo reports
`NoCompatibleStream`. Direct file requests recheck the account limit
even with a known source ID. This is a selection rule for original
files. It does not cap short traffic bursts or generate a lower-rate
version.

Login, PlaybackInfo, HEAD and unsatisfiable ranges consume no slots.
The first successful media GET or start notification claims a slot.
At capacity, a new Direct Play GET returns 429 without media bytes.
Pass the same `PlaySessionId` for repeated requests. If a GET arrives
before the start notification, GMS can associate it with the same login,
item and file. A completed range does not end playback.

Plezy can omit `PlaySessionId` from Direct Play reports. GMS then requires
exactly one live video GET slot matching the account, login, item, edition
and file. Only a start can claim an unbound slot. A stop cannot close an
explicitly identified stream or a new GET before its start. After a second
start without an ID for the same file on the same login, a delayed stop
from the previous play is indistinguishable from a current stop.

Stop releases the slot. A failed transfer releases its own request
generation. Idle slots expire after 90 seconds without a report, ping,
range request or active transfer. Long transfers check the lease as
bytes are read at 30-second intervals. If a client disappears without a
stop notification, its slot can remain occupied until expiry.

## Direct Play

The server lists approved files on `/Items/{itemId}/PlaybackInfo`. Use the
selected source ID as `MediaSourceId` when requesting the original through
`/Videos/{itemId}/stream`. Every request checks the authenticated account,
library grant, item, source and current file identity. HEAD returns the full
length. GET accepts a single byte range. No transcoder is required.

Movie and episode details include available sources and the first source's
tracks. Opening details does not reserve a playback session. GMS checks
the account's remote bitrate limit before advertising a source.
Catalog and recent-item pages include the duration and container of the
first scanned version. The database selects this summary for the requested
page without opening media files.

Prefer the MediaBrowser authorization header. [Plezy](../contracts/clients.md)
also sends a session credential in the URL for reads of item images
(`api_key`) and original videos (`ApiKey` with `DeviceId`). These values
grant access as the signed-in user. Use encrypted transport. Disable URL
query logging and caching at reverse proxies and keep full media URLs out
of screenshots and support requests. Integration keys cannot play media.

The scanner records channel counts and sample rates when available
from the MP4 AAC configuration or Matroska audio elements. Rescan older
libraries to populate these fields. PlaybackInfo omits unknown values.

The [playback tests](../apps/gms-server/tests/playback.rs) show how to scan
the [generated media](../contracts/reference/README.md), assign editions,
log in and read the original bytes with a disposable database.

## Multi-file movies

For a movie stored in sequential files, scan all files and link them
to one edition. An administrator can call `gms_store::parts::replace`
with the movie, edition and first file as a `Primary`, followed by the
ordered list of remaining files and their display names. GMS does not
infer a sequence from filenames. Replacing the list retires omitted
links. An empty list keeps only the opening file. Adding a retired part
again requires explicit reactivation of its edition link. Clearing a
mapping leaves the media files untouched.

The opening file represents the movie in the catalog and Seerr.
`GET /Videos/{itemId}/AdditionalParts` lists the continuations of the
default edition. Each has a separate ID usable for details, PlaybackInfo
and original video requests. The list ends at the first missing, ambiguous
or over-limit file. See the [three-file example](../contracts/reference/playback.md#additional-parts).

## Original file downloads

`GET /Items/{itemId}/File` returns the original video. Use
`GET /Items/{itemId}/Download` for an attachment with the original
basename. Both require a user session in the authorization header.
Each request checks library access, download permission, bitrate and
file identity. Downloads count toward the account's streaming limit.
Repeated ranges for the same file and session share one download slot.
A simultaneous player has its own slot. Removing download access stops
the transfer at its next 30-second renewal without stopping the player.

Administrators can post `{"EnableContentDownloading":false}` to
`/Users/{userId}/Policy` to turn off both routes. The default is true.
This setting leaves Direct Play available. A client with Direct Play
access can still save the original stream.

`EnableVideoPlaybackTranscoding` is a separate account flag, initially
false. It cannot override the server setting or enable an unavailable
encoder. See [policy and transfer checks](../contracts/reference/playback.md).

## Media segments and bandwidth probes

Clients can read intro, credits and other timed ranges from
`GET /MediaSegments/{itemId}`. Use `includeSegmentTypes=Intro,Outro` to
filter the default file. An administrator can import ranges with the
Rust function `gms_store::media_segments::replace`. Each batch replaces
the markers for one item, edition and file. A missing grant hides the
item. An accessible file without markers returns an empty page.

An authenticated `GET /Playback/BitrateTest` returns random bytes.
Use the actual response length to estimate throughput. The
[probe sizes](../contracts/reference/playback.md#bandwidth-probe) round
up to a power of two with a 16-byte minimum. The server generates at
most 64 KiB per frame. Neither read reserves a playback slot.

## Media worker

The worker indexes one [supported Matroska
source](../contracts/media/README.md#selected-track-remux) per job. It
copies the selected compressed packets on demand. It has no TCP
listener, database or user session. Keep the two processes under the
same unprivileged user. Mount the physical media root read-only and
expose a dedicated private directory for the Unix socket. Do not mount
server credentials or the PostgreSQL data directory in the worker.

Build both programs from the repository root. Start the worker in a
separate environment. For a local test with an existing physical media
directory and a new private socket directory use the following commands.

```sh
cargo build --locked -p gms-server -p gms-transcoder
mkdir -m 700 /absolute/path/to/run
env -i GMS_MEDIA_ROOT=/absolute/path/to/media \
  GMS_WORKER_SOCKET=/absolute/path/to/run/worker.sock \
  ./target/debug/gms-transcoder
```

The socket directory must have mode 0700 and be outside the media
root. Both paths must be absolute and physical. The worker locks the
directory, refuses an active listener and can recover a stale socket
after a crash. It keeps jobs in memory. Restarting loses all jobs.
No fragments or decoder caches are written to disk.

The [private v1 contract](../crates/gms-types/src/jobs.rs) accepts
`POST /v1/jobs` with a random ID, a relative file name, the original
device, inode, length and modification time, Matroska track numbers,
the start in nanoseconds and target `fragmented_mp4`. Expect 201 for
creation, 200 for a retry, 409 for conflicting reuse and 422 for a
version mismatch. No absolute path or parent traversal is accepted.
An inaccessible file or unsupported combination enters `failed`.

Read or cancel a job with GET or DELETE on `/v1/jobs/{id}`.
A ready job lists the actual first sync time and fragment durations in
nanoseconds. Read `/init` and `/segments/{index}` relative to the job,
starting at zero. Progress counts distinct fragments generated. A
client disconnect can occur after generation. The worker checks the
file identity on the original handle and at the current path before
returning media. Cancellation prevents further reads. An in-flight
filesystem operation can hold a slot until it returns.

The current bounds are eight active jobs, sixteen concurrent reads
and 64 records per worker. Jobs expire after 90 idle seconds. Failed
and cancelled IDs are retained for 20 seconds to handle late retries.
These are resource bounds for this worker, separate from account limits.

Run `cargo test --locked -p gms-transcoder` for lifecycle and socket
checks. Run `cargo test --locked -p gms-server --test worker` for the
server client talking to a separate worker with a synthetic MKV.

## HLS playback

To opt in, set the same `GMS_WORKER_SOCKET` and `GMS_MEDIA_ROOT` on
the server and worker. Keep the environment of each process separate.
The server needs `DATABASE_URL`. The worker rejects that variable.
Use the same physical file paths, device IDs and inodes in both
processes. Only configured libraries under this one root can use the
worker. Leave both variables unset for Direct Play only. A worker
outage does not prevent server startup or Direct Play.

For the initial [supported profile](../contracts/media/README.md#selected-track-remux),
POST to `/Items/{itemId}/PlaybackInfo` with the selected
`MediaSourceId` and the following fields. This example selects the
second AAC stream of the three-track test file by its zero-based index.

```json
{
  "EnableDirectPlay": false,
  "EnableDirectStream": true,
  "AllowVideoStreamCopy": true,
  "AllowAudioStreamCopy": true,
  "AudioStreamIndex": 2,
  "StartTimeTicks": 0,
  "DeviceProfile": {
    "TranscodingProfiles": [
      {
        "Type": "Video", "Context": "Streaming", "Protocol": "hls",
        "Container": "mp4", "VideoCodec": "h264", "AudioCodec": "aac"
      }
    ]
  }
}
```

This path supports explicit stream copy. It requires a matching simple
profile, no subtitle selection and a source within the applicable
original bitrate limit. The worker checks the actual codec headers,
timing and container layout on the first playlist GET. An unsupported
file can fail there. There is no lower-rate encoder or subtitle burn-in.

Resolve the returned `TranscodingUrl` against the server. Send the same
authenticated MediaBrowser header on every GET, including relative
initialization and segment URLs. No URL contains a user credential.
The first playlist request acquires a playback slot. Repeated reads
and seeks use that same slot. Submit another PlaybackInfo request with
the original `PlaySessionId` query parameter and new `StartTimeTicks`
to seek. The server returns a new URL at the preceding sync frame and
invalidates the previous presentation. The other devices keep theirs.

Report playback and stop through `/Sessions/Playing` and its normal
progress, ping and stop routes. A stop also cancels a presentation
before the first playlist GET. On restart or after 90 idle seconds,
request fresh PlaybackInfo. The server retains at most 1024 current
presentations and the worker regenerates fragments on demand.

Run the PostgreSQL-backed service checks with
`cargo test --locked -p gms-server --test playback hls:: -- --ignored`.
The tests use a separate worker process and a synthetic MKV. Native
client compatibility requires a separate run on each target device.
