<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Setup and sign-in observations

These are black-box results from the [Jellyfin 12.4.0 reference](README.md)
and local GMS 0.1.0 tests on PostgreSQL 19.0. Use only disposable accounts.
JSON responses used `application/json; charset=utf-8`. Denials of protected
requests had empty bodies. The sign-in errors below used `text/plain`.
The comparison ignores host-specific names and addresses, generated IDs,
timestamps and request identifiers. IDs must still agree within each run.

## Setup

Start with an empty configuration. Read both user paths before the
first submission. Send the initial configuration, a nonempty local
username and password, the remote access setting and the completion
request in that order. Repeat the calls after completion as the initial
administrator, an ordinary account and an anonymous caller.

| Method and path | Initial call | Administrator after completion | Ordinary account | Anonymous after completion |
| --- | --- | --- | --- | --- |
| GET /Startup/Configuration | 200 | 200 | 403 | 401 |
| POST /Startup/Configuration | 204 | 204 | 403 | 401 |
| GET /Startup/FirstUser | 200 | 200 | 403 | 401 |
| GET /Startup/User | 200 | 200 | 403 | 401 |
| POST /Startup/User | 204 | 403 | 403 | 401 |
| POST /Startup/RemoteAccess | 204 | 204 | 403 | 401 |
| POST /Startup/Complete | 204 | 204 | 403 | 401 |

Both servers returned the four setup fields and the name alone for the
first user. A read after a configuration change reflected the new values.
A numeric server name of 7 came back as the string `"7"`, with the omitted
language fields empty. A null configuration or remote access object
returned 400 with a required-body error and the missing argument name.
An empty remote access object returned 204. An empty first-user object
before setup returned 400 with a password error. After setup the same
request returned 403 for the administrator and left the name unchanged.
The GETs have no body or path parameters. Completion takes no input body.

There are setup differences. The reference suggested the container user
before setup, while GMS left the name blank. On a second empty reference,
submitting the first user before reading the initial user returned 404.
GMS supports the direct POST. GMS protects setup settings as soon as the
first account exists. It allows one anonymous completion after that claim.
GMS does not permit replacing the owner through the wizard.

## Sessions

| Request | Observed outcome and subsequent check |
| --- | --- |
| GET /System/Info/Public | Anonymous 200 before and after setup. The completion flag changed and the server ID survived a restart. No required parameters. |
| POST /Users/AuthenticateByName | Valid client and password returned 200 with a user, server ID, device session and token. Missing client metadata or an empty credential object returned 400. An incorrect password returned 401. A correct password after administrative disablement returned 403. No rejected sign-in created a usable session. |
| GET /Users/Me | 200 returned the signed-in account and its policy. The missing, replaced, logged-out or disabled session returned 401. No request body or required path parameters. |
| POST /Sessions/Logout | A valid session returned 204. A second logout, a subsequent profile request and an anonymous logout returned 401. No request body or required path parameters. |
| DELETE /Devices | On a disposable device, the current user profile returned 200 before administrator removal. Removal by device ID returned 204. Profile and logout then returned 401 with empty bodies. A separate device still returned 200 for its own profile. |

The GMS [API tests](../../apps/gms-server/tests/api.rs) compare selected
fields, error responses and the setup role matrix. The [process tests](../../apps/gms-server/tests/identity.rs)
use independent TCP connections and restart the server with the same
database. The [upgrade tests](../../crates/gms-store/tests/setup_owner.rs)
preserve the server and account IDs with zero, one or several administrators.
The [policy tests](../../apps/gms-server/tests/policy.rs) exercise changes
to roles and grants, rejected self-promotion and disabled sessions.
The [playback policy comparison](playback.md#video-playback-policy)
separates account readback from actual media delivery.

The product and authentication provider names identify GMS. The local
address is advertised for a concrete listen address only. Account
preferences start with defaults. Full policy fields and device capabilities
remain incomplete. Expiry and explicit administrator revocation have
[local tests](../../crates/gms-store/tests/sessions.rs). The
[device management comparison](#device-management) covers API revocation.

On the disposable 12.4.0 reference, the administrator temporarily set
`InactiveSessionThreshold` to 1 and read it back. A device idle for 133
seconds and an active control both received 200 from `GET /Users/Me`.
A separate idle device still received 200 after 311 seconds. The
administrator restored the original value of 0 and verified it. This
does not establish a token lifetime or demonstrate natural expiry.
These observations do not count as an automated replay of every field.

## Account directory

These observations use hidden local accounts in the unmodified Jellyfin
12.4.0 container. The two provider operations and the public list have
no required input. No missing-field cases apply to them.

| GET | Administrator | Ordinary account | Anonymous |
| --- | --- | --- | --- |
| /Users | 200, accounts sorted by name | 200, both accounts | Empty 401 |
| /Users/{userId} | 200, selected profile | 200, either profile | Empty 401 |
| /Users/Public | 200, empty array | 200, empty array | 200, empty array |
| /Auth/Providers | 200, one Id and Name pair | Empty 403 | Empty 401 |
| /Auth/PasswordResetProviders | 200, one Id and Name pair | Empty 403 | Empty 401 |

An unknown UUID returned the JSON string `"User not found"` with 404.
A malformed UUID produced a 400 with a `userId` error. The list accepted
`isHidden` and `isDisabled` regardless of casing and used the first
value, even when blank. A blank meant no filter. Supplying two invalid
values returned one 400 with both fields. The anonymous request still
returned an empty 401.

GMS restricts regular users to their own profile and returns the same
404 for another account and an unknown one. All profiles have
`IsHidden=true`. Publishing accounts is unsupported. GMS reports the
local provider ID `Gms.Local` for both operations and in the policy.
The [provider checks](../../apps/gms-server/tests/policy/providers.rs)
verify names, IDs, role restrictions and the complete GMS policy round
trip. Linking an OpenID Connect identity adds a separate sign-in flow.
The [store checks](../../crates/gms-store/tests/directory.rs) include
accounts without activity timestamps, current roles and disabled targets.

### Library grants

For #102 T1 and T3, create two additional regular users. The administrator
submitted full policies with one folder each to `POST /Users/{userId}/Policy`.
On Jellyfin 12.4.0 the two 204 responses left A with Films and B with TV.
Both directory entries agreed with the individual reads. B's attempt to
grant TV to A returned an empty 403. A still saw Films and B still saw TV
after a new sign-in. The administrator then changed only A to TV. Both
reads showed TV and B's policy was unchanged. Each reference user also
saw the Playlists view. The [GMS directory tests](../../apps/gms-server/tests/policy/directory.rs)
check the two grants before and after the change. The [policy tests](../../apps/gms-server/tests/policy.rs)
sign in again as both users after an unauthorized update.

Anonymous updates returned 401. For an administrator, a missing user
returned JSON 404. A malformed ID or a null JSON body produced 400 with
errors for `userId` or `newPolicy` respectively. A request without a
content type returned 415. GMS requires named fields and rejects unknown
restrictions. Error details for individual type conversions and support
for all reference policy fields remain incomplete.

## User creation

On the disposable Jellyfin 12.4.0 instance, an administrator sent
`POST /Users/New` with a name alone. It returned 200 with an ordinary
user ID, server ID, configuration and policy, without activity times.
Repeating that name returned 400 as plain text. A missing name returned
400 with JSON validation details. A regular user received an empty 403
and anonymous access returned an empty 401.

The [GMS tests](../../apps/gms-server/tests/new_user.rs) check these
outcomes. New GMS users start with no library grants. For an omitted
password, GMS reports no credential and requires activation. The
reference returned true for `EnableAllFolders`, `HasPassword` and
`HasConfiguredPassword` in the same response. The
[one-time link and QR flow](../../docs/development.md#account-activation)
is specific to GMS.

## Editing and deleting accounts

The [profile tests](../../apps/gms-server/tests/new_user/profile.rs) cover
the following cases on GMS. The same operations were exercised on two
synthetic accounts on Jellyfin 12.4.0 and GMS 0.1.0 in OrbStack.

| Request | Successful operation and follow-up | Denial and bad input |
| --- | --- | --- |
| POST /Users | The owner and an administrator could each rename the account with a full UserDto. The 204 left the same ID. GET /Users/Me showed the new name and configuration. | Anonymous 401. A different regular account received a JSON string with 403. A duplicate name produced plain text 400. A name without the required policy provider IDs gave validation errors for both IDs. |
| POST /Users/Configuration | An owner submitted German audio, French subtitles, disabled autoplay and disabled hiding of played titles. A 204 and profile read confirmed all four fields. Sending just Smart subtitle mode restored the other defaults. The administrator restored the original settings with userId. | Anonymous 401. A different regular account received a JSON string with 403. Unknown mode or null body gave 400. Missing content type gave 415. |
| DELETE /Users/{userId} | Administrator deletion returned 204. The deleted user's profile request returned 401 and the other account remained usable. | Anonymous 401 and non-administrator 403 were empty. A malformed ID gave 400. Repeating deletion gave JSON 404. |

Both POST routes accept the current account by default. A malformed
query ID gave 400, an absent account gave 404. GMS rejects multiple
target IDs and inconsistent profile IDs. Only the policy route changes
permissions. Self-deletion is disabled. See the [transaction tests](../../crates/gms-store/tests/manage_accounts.rs)
for rollback and simultaneous deletions.

GMS preserved the changed name, ID, configuration and policy across a
server restart. The two servers agreed on all returned configuration
fields in the full and minimal updates except CastReceiverId. Jellyfin
reported a default receiver ID. GMS has no default Cast receiver.
Persisting a preference does not verify its effect in every player.

## Password changes and recovery

On both servers, use two devices and change the local password on one
with `POST /Users/Password`. A 204 kept that session valid. The other
device got 401 from `GET /Users/Me`. After signing in again, an
administrator assigned a password with `?userId=...` and `NewPw`.
Both devices then received 401 and a fresh sign-in succeeded. A wrong
current password and an attempt on a different account by an ordinary
user gave distinct 403 JSON strings. Anonymous submission returned 401.
A malformed ID or a null body gave 400. An absent account gave 404.

The [password tests](../../apps/gms-server/tests/new_user/password.rs)
also verify unused invitations and non-disclosure of submitted values.
The [store tests](../../crates/gms-store/tests/change_password.rs) cover
concurrent changes and failure to revoke a session. GMS requires a new
nonempty password. Clearing credentials with ResetPassword and legacy
hashed input are unsupported.

The two recovery routes accept anonymous requests. A null body, missing
field or blank string gave JSON 400. On the local reference,
`POST /Users/ForgotPassword` returned 200 with PinCode, an expiry and
a file location. Submitting the fixture's server-issued PIN to
`POST /Users/ForgotPassword/Pin` returned 200 with Success true and
one account in UsersReset. An invalid test PIN gave plain text 404.

GMS returns ContactAdmin for every nonblank name without looking up an
account. An administrator can issue a one-time invitation or assign a
password. GMS creates no PIN files. A nonblank PIN gives plain text 404
and cannot consume an invitation. This provider difference is intentional.

The live comparison covered 65 paired responses including setup of
the two accounts, library changes, edits, password changes, recovery
and deletion. All 65 status codes and Content-Type values or omissions
agreed. This includes the different recovery actions returned with 200.
The successful PIN submission was specific to the reference. The check
compared selected profile fields and outcomes, not complete responses.
GMS subsequently added validation field paths for invalid mode and
administrator flag values. Diagnostic text can still differ.

## Device management

With an administrator and a disposable regular client, compare unmodified
Jellyfin 12.4.0 and GMS 0.1.0 on Linux arm64. The five operations returned
empty 401 responses without authentication and empty 403 responses to
the regular client. For administrator requests, compare the following.

| Request | Observed result on both servers |
| --- | --- |
| GET /Devices | 200. The list starts at zero and the total matches its length. The regular user's ID with all devices enabled produced the same list. Malformed user ID returned JSON 400. An absent account returned plain text 404. |
| GET /Devices/Info | 200 with the same device as in the list, including the original name, app and version, last user, UTC activity time and initial capabilities. The custom label appears separately when set. Missing ID returned 400. The removed device returned 404. |
| GET /Devices/Options | Missing ID returned 400. Before the first save, 404. After a save, 200 with an integer ID and an external device ID. Clearing the label omitted the name and preserved the ID. |
| POST /Devices/Options | Setting a label, clearing it with `{}` and resubmitting the saved object each returned 204. A missing ID and a null document returned 400 with different field errors. |
| DELETE /Devices | 204. The revoked token failed on the next profile request with 401. The administrator stayed signed in. Options remained readable, repeated deletion returned JSON 400 and signing in again restored the saved name in the login response. |

Across 36 paired requests the status and content type or its absence
matched. Compare the selected device and option objects after resolving
local IDs and checking timestamp format. The installations have different
device populations. GMS uses sign-in and playback time for device activity.
GMS rejects an absent, blank, repeated or ambiguous deletion target with
400. The reference returned 204 when the ID was omitted. GMS also rejects
conflicting body IDs, control characters and labels over 256 characters.
Device labels are shared by external ID. API logins and administration
browser sessions have separate replacement and revocation rules.

See the [HTTP cases](../../apps/gms-server/tests/devices.rs) and
[database and upgrade tests](../../crates/gms-store/tests/devices.rs).
Session commands and capabilities are tracked in
[#91](https://github.com/mpwg/gms/issues/91).

## Session capabilities

Use two independent devices A and B on one ordinary account, plus a
separate administrator. On unmodified Jellyfin 12.4.0 and GMS 0.1.0,
compare the IDs in the login results with `GET /Sessions`. Both returned
200, scoped the regular account to its own devices and let the administrator
see both. The `deviceId` filter matched case-insensitively. A positive
`activeWithinSeconds` filtered older activity. Zero and negative values
did not. Malformed seconds and controller UUIDs produced 400 with a
separate field error for each. All three routes returned 401 anonymously.

- POST `/Sessions/Capabilities` accepts repeated and comma-separated lists,
  preserves duplicates and skips unknown names. Invalid booleans return
  400. A successful report returns 204. An empty query restores empty
  lists, media control off and persistent identifiers on.
- POST `/Sessions/Capabilities/Full` replaces the report from a JSON
  object. An empty object defaults both booleans to false. Unknown list
  entries, invalid profile enums and a null document returned 400.
  Missing media type returned 415. An unknown session ID on either
  route returned plain text 404. A valid report returned 204.
- Report video and audio on A with `SupportsMediaControl=true`. The
  readback kept that value inside `Capabilities`. Without a command
  channel, both top-level control flags remained false. B's report and
  the initial device info stayed unchanged. Addressing B by session ID
  from A changed only B. The administrator's device label appeared in
  the session list. A replacement login starts with fresh capabilities
  in GMS.

The paired run matched status and content type or its absence on 82
requests. Of these, 56 returned JSON. Compare the selected devices,
normalized profile fields and error keys, resolving local IDs separately
and omitting activity timestamps and network addresses. GMS never sends
the remote endpoint. It permits capability changes only within one
account. GMS bounds the input and stored document to 64 KiB each and
each profile list to 256 entries. Play state, queues, session lifetimes
and control while connected require separate checks.

See the [HTTP cases](../../apps/gms-server/tests/devices/sessions.rs),
[profile cases](../../crates/gms-store/src/client_profile.rs) and
[database cases](../../crates/gms-store/tests/active_sessions.rs).

## Remote commands

On both servers, connect two synthetic clients to `/socket` with separate
MediaBrowser credentials for the same regular account. Each upgrade
returned 101. Each connection received `ForceKeepAlive` with data 60,
then `KeepAlive` without data after the client's JSON heartbeat. Each
message had a distinct 32-character hexadecimal ID on that socket.

A reported `SupportsMediaControl=true`. While connected, both control
flags became true. A was the sole result for the user's
`controllableByUserId` query. B remained connected with both flags false.
Using A's session ID, send the following POST requests from B unless
otherwise indicated. Each returned 204. A received the six events in
order. B received no copy.

| Suffix under /Sessions/{sessionId} | Event and selected data |
| --- | --- |
| Playing/Pause | Playstate, Pause, authenticated controller |
| Command/Select | GeneralCommand, Select, empty arguments |
| Playing/Seek from the administrator | Playstate, Seek, 123400000 ticks, administrator ID |
| Message | GeneralCommand, DisplayMessage, header and text, string timeout 2000, zero controller ID |
| Command | GeneralCommand, SetVolume, string volume 40 |
| System/GoHome | GeneralCommand, GoHome, empty arguments |

A third, unrelated user received plain text 403 on Playing/Stop. Neither
socket received Stop. For 13 requests in this sequence and 28 separate
command checks, status and content type or absence matched. The latter
include anonymous 401s, unknown session IDs, missing JSON, invalid names
and malformed seek positions. Message comparisons normalized generated
IDs and checked the controller's identity.

GMS accepts one active command channel per login with up to 16 queued
events. It rechecks session access before delivery. A disconnect removes
the channel. GMS still lists the valid login, while the reference removed
both closed connections from this session list. GMS rejects mismatched
controller IDs and limits command bodies to 16 KiB. Starting a new item,
viewing and additional session users are separate operations.

See the [socket tests](../../apps/gms-server/tests/session_socket.rs),
[command errors](../../apps/gms-server/tests/devices/commands.rs) and
[database checks](../../crates/gms-store/tests/session_control.rs).

### Playback state after a denied stop

Start a movie on A, report a Direct Play position of 9,000,000 ticks,
then read A's session from B. From an unrelated ordinary account send
`POST /Sessions/{sessionId}/Playing/Stop` and read A again. In the
12.4.0 reference and GMS 0.1.0, the response was plain text 403.
Neither socket received a Stop event. Both reads showed the same item,
source and position. A's next progress report advanced the position
to 12,000,000 ticks. Only the player's own stop cleared the item.
Both servers sent a UserDataChanged message to each device after the
player stopped. No remote Stop appeared on either device.

GMS returns a reduced item summary, resolves the title for the reader
and omits the file path. The source must have a matching active
playback slot, an available file and a current library grant. A remote
command by itself never updates the reported player state.

See the [live state HTTP tests](../../apps/gms-server/tests/playback/now_playing.rs)
and [slot and grant checks](../../crates/gms-store/tests/now_playing.rs).

### Queues, display commands and viewing reports

On unmodified Jellyfin 12.4.0 and GMS 0.1.0, connect A and B on one
ordinary account. From B, issue these POST requests for device A.

| Request under /Sessions/{sessionId} | Observed on A |
| --- | --- |
| Playing with PlayNow and one movie | Play with one ID and the sender's user ID |
| Playing with PlayNext and two movies | Play in request order, audio 1, subtitles -1, start index 1 and 5,000,000 ticks |
| Viewing with the first movie's ID, type and name | GeneralCommand with DisplayContent, the three arguments and an all-zero controller ID |

Both servers returned 204. The three events agreed after checking and
normalizing IDs and each catalog's title. B received none. The session
still had no current movie. A's `POST /Sessions/Viewing` set
`NowViewingItem` to the first movie. B sent another report naming A's
session and the second movie. The second movie replaced the first.
`NowPlayingItem` remained absent. GMS omits media paths and uses the
reader's preferred language for this summary.

Anonymous requests returned 401 on all three routes. Another ordinary
account received 403 for both commands. Missing required fields returned
400 with validation details. An unknown target returned 404. Four
status differences occurred in the combined 53 HTTP checks here and
in the membership checks below.

| Input | Jellyfin | GMS |
| --- | --- | --- |
| Play with an unknown item | 204 and an empty list | 404 without delivery |
| Display with an unknown item | 204 and a command | 404 without delivery |
| Display with a malformed item ID | 204 | 400 |
| Report with a malformed item ID | 500 | 400 |

When both display type and ID were invalid, GMS reported both fields.
The reference named only the type. The other 49 status and content-type
checks agreed. GMS validates media access before queuing and again before
delivery, including IDs in general command arguments. No client report
confers access. See the [media command tests](../../apps/gms-server/tests/session_socket.rs)
and [report checks](../../crates/gms-store/tests/active_sessions.rs).

### Additional session users

For `/Sessions/{sessionId}/User/{userId}`, both methods returned 401
without a login and 404 for an unknown session. An administrator's
POST returned 204 twice. Both session reads showed exactly one entry
with the added user's ID and name in `AdditionalUsers`. POST by the
owner or another ordinary user returned 403. An unknown user returned
400 on addition and 204 on removal. The added viewer could leave with
DELETE. A repeated administrator removal returned 204 with no members.

GMS stores membership on a single API login. This is separate from
SyncPlay. Members gain no grants or control rights and cannot report
what another account is viewing. GMS does not copy play state to added
viewers. See the [membership tests](../../apps/gms-server/tests/devices/members.rs)
and [store tests](../../crates/gms-store/tests/session_members.rs).

### Personal change notifications

On unmodified Jellyfin 12.4.0 and GMS 0.1.0, open sockets A and B on
the same account. Add a movie, an episode, a season and a series to
favorites in separate runs. For each addition, both devices received
one `UserDataChanged` event carrying the account ID and a `UserDataList`.
The first entry identified the favorite and the second its parent.
Compare item IDs to each server's own catalog. The reference movie
parent was a Folder distinct from the CollectionFolder in UserViews.
GMS uses the library ID directly. For an episode the parent was its
season on both servers.

The item ID is compact. Movie and series keys use hyphenated UUIDs.
The key for season 2 ends in `002` after the series UUID. Episode 3
of that season ends in `002003`. These keys are separate from the
edition key on a GMS resume page. Parent entries include the number
of unplayed titles and the percentage played. Counts and playback
dates vary between catalogs and test histories. For example, after
the stop above each library had two unplayed movies, out of four on
the reference and three on GMS.

GMS sends a fresh snapshot after a successful personal write or a
first active stop. It rechecks the receiving login and its library
access. It does not notify other accounts, including administrators.
Two changes in quick succession can produce separate snapshots in GMS.
The reference combined a season removal and series addition in one
three-entry event. The separate series test returned two entries.
See the [socket scenarios](../../apps/gms-server/tests/session_socket/changes.rs),
[session checks](../../crates/gms-store/tests/user_changes.rs) and
[identifier cases](../../crates/gms-store/tests/user_data.rs).

## SyncPlay groups

Use the [12.4 OpenAPI document](https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json)
and two WebSockets on separate regular accounts with access to the
same test movies. On Jellyfin 12.4.0 and GMS 0.1.0, the following
membership sequence produced the same status, participants and ordered
events after resolving IDs and checking UTC timestamp formats.

| Action | HTTP and state | WebSocket observations |
| --- | --- | --- |
| A sends POST /SyncPlay/New with GroupName | 200. One participant, state Idle | A gets GroupJoined with the group and then Stop with zero position and playlist ID |
| B reads GET /SyncPlay/List | 200. The same group appears once | No membership change |
| B sends POST /SyncPlay/Join with GroupId | 204. GET /SyncPlay/{id} shows the same two names to both clients | B gets GroupJoined and Stop. A gets UserJoined with B's name |
| B sends POST /SyncPlay/Leave | 204. Only A remains | B gets GroupLeft with a hyphenated ID. A gets UserLeft |
| A leaves | 204. Reading the group returns JSON 404 | A gets GroupLeft |

Two devices on one account have independent memberships. The name
appears once even though the other device receives UserJoined and
UserLeft. An absent group on Join returned 204 with GroupDoesNotExist
on the socket. Leaving without a group returned 403. A malformed ID
in the GET path returned an empty 404. New and Join returned 415
without a content type and 400 for a null document. An empty object
created an unnamed group on New. A name of 201 characters failed.
List and Leave take no document or path argument.

All five membership routes returned 401 anonymously. With JoinGroups
the second account could join but could not create a group. With None
it received 403 on all five. The 63 status and content-type checks
also include policy updates, account reads, two denied Pause requests
and repeat joins. GMS caps
groups at 128 and members per group at 64. The server discards a
membership on the next access check if a login or permission expires.

See the [membership tests](../../apps/gms-server/tests/session_socket/groups.rs),
[policy and error cases](../../apps/gms-server/tests/devices/sync_play.rs)
and [login and library checks](../../crates/gms-store/tests/sync_play.rs).

### Queue and clock

The same two regular logins used a dedicated socket each. A third
login stayed outside the group. These 17 operations are POSTs under
`/SyncPlay`. The accepted commands below returned an empty 204 on
Jellyfin 12.4.0 and GMS 0.1.0.

| Input | Observed state and events |
| --- | --- |
| SetNewQueue with movies A and B at index zero | Both devices received PlayQueue with the same two distinct playlist IDs. The group entered Waiting. |
| Ready at zero, paused, first from one device and then the other | The first device received Pause. Both received Unpause for the same UTC instant about one second after emission, then StateUpdate with Playing. |
| Pause from the outside login | Empty 403. No Pause event on either socket. Both group and selection stayed unchanged. |
| NextItem with the first playlist ID, then Ready from both devices for the second ID | Both received index one for B, saw Waiting on separate reads, then resumed together on B. |
| Ping with 32 ms, Pause by a member, Seek to 15,000,000 ticks, Unpause | Paused, then Waiting at 1.5 s. Unpause left both waiting for readiness. |
| SetIgnoreWait on the first device, Buffering and then Ready from the second | The group reported Buffer and stayed Waiting until the second device was ready, then resumed. Stop returned the group to Idle. |
| Queue another A and insert another B using QueueNext, MovePlaylistItem to index three, RemoveFromPlaylist by ID | The two devices saw the same order. Only the addressed occurrence moved or disappeared. |
| SetRepeatMode to RepeatAll, SetShuffleMode to Shuffle and back to Sorted, SetPlaylistItem to the first occurrence and PreviousItem | The current occurrence survived shuffling. Sorted restored the original order. Previous wrapped to the last entry. |
| RepeatOne then NextItem, clear with and without the playing entry | Next selected the same occurrence. Clearing everything emitted RemoveItems followed by Stop. |
| RepeatNone and PreviousItem before the first or NextItem after the last | Idle without Stop. Selecting a retained occurrence worked. When one member left while waiting for the new selection, the other received UserLeft, Unpause and Playing. |

All 17 returned 401 anonymously. A signed-in nonmember received 403
before body parsing except on Ping, which accepted an empty JSON object.
For each of the 14 commands with input, members received 415 without
a media type and 400 with a null JSON document. Pause, Unpause and
Stop have no input fields. Error comparisons check status, media type
and field names where applicable. Validation text can differ.

The control runs matched 185 HTTP status and content-type pairs,
30 group reads or creation responses on state, name and participants,
and 132 ordered socket events in five paired runs. Compare queue
entries by movie and occurrence, and compare the selected occurrence
and the set of entries during random shuffle. Check UTC timing within
each run. Generated IDs, absolute dates and random order vary. A
separate four-second seek on a two-second clip stopped at the clip's
duration. The Rust tests use two-second fixtures for this boundary.

GMS limits a queue to 256 entries and request bodies to 16 KiB.
It rechecks grants for the full queue and rejects an edit that would
expose a title to another participant. The readiness check allows
half a second of position error. The server schedules a shared start
one to five seconds ahead using reported latency. These are local
policies. The runs used API clients. They do not measure display
alignment, long-term clock drift, packet loss or physical player
behaviour. GMS does not time out a member that never reports ready.

## Quick Connect

Use the [Jellyfin flow](https://jellyfin.org/docs/general/server/quick-connect/)
with a new device and a separate, signed-in test account. On the unmodified
12.4.0 reference the following requests used JSON with a UTF-8 charset
unless stated otherwise. Omit codes, secrets and tokens from reports.

| Request | Observation |
| --- | --- |
| GET /QuickConnect/Enabled | Anonymous 200 with true. No input required. |
| POST /QuickConnect/Initiate | With app name, version, device and device ID, 200 returned a pending request, six-digit code, 64-character secret, client fields and UTC time. Missing or partial client headers returned plain text 400. |
| GET /QuickConnect/Connect | Polling with the secret returned 200. The same code and secret were present before and after confirmation. The flag changed to true and the date advanced. Omitting the secret returned 400. |
| POST /QuickConnect/Authorize | Anonymous approval returned an empty 401 and the request remained pending. A signed-in viewer supplied the code and received 200 with true. Omitting the code returned 400. |
| POST /Users/AuthenticateWithQuickConnect | The pending exchange returned plain text 404. The confirmed exchange returned 200 with the account, device session, server ID and token. The new session read its profile and logged out. Missing JSON and a missing Secret field each returned 400 with different validation details. |

GMS binds each grant to the original app and device. An authenticated
viewer can confirm access only to their own account. The confirming
session must remain valid at exchange. GMS consumes the grant in the same
transaction that opens the session. A later poll returns 404. A poll on
the reference still showed a confirmed request after sign-in.

GMS allows up to 256 outstanding grants. Each expires five minutes after
creation. Five failed confirmations within one minute temporarily block
further attempts by that account. The [store tests](../../crates/gms-store/tests/quick_connect.rs)
exercise concurrent use, expiry, revocation and rollback. The
[HTTP tests](../../apps/gms-server/tests/quick_connect.rs) cover the
two-device flow. See the [client runs](../clients.md) for initiation in
Plezy and Seerr with approval from a separate API session.
