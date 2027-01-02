<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Client checks

## Quick Connect

Use a fresh client profile with the Jellyfin connection type. Select Quick
Connect, wait for the six-digit prompt and approve the displayed code from
a separate, authenticated regular account on the same server. Use
`POST /QuickConnect/Authorize` as described in the
[account checks](reference/accounts.md#quick-connect). Expect HTTP 200 with
`true`, automatic sign-in and the approving account's identity.

The clients below ran unmodified with synthetic media and test accounts in
an isolated network. The GMS tests used version 0.1.0. The Plezy test used
the [Linux arm64 package](https://github.com/edde746/plezy/releases/tag/2.26.0)
on Debian 13 with a virtual display. The Seerr test used the
[browser setup](seerr.md) with a new database.

| Client | Server | Initiation and sign-in | Approval in the client |
| --- | --- | --- | --- |
| Plezy 2.26.0, X11 | Jellyfin 12.4.0 | Discovery found the reference. After approval the correct profile and both libraries appeared. | No control found in the profile menu or Connections settings. |
| Plezy 2.26.0, Wayland | GMS | Manual address entry worked. The client retried a 405 on GET with POST to `/QuickConnect/Initiate`. Polling, exchange and `/Users/Me` succeeded. | Untested. |
| Seerr 3.5.2, browser | GMS | After approval Discover opened and the profile menu showed the expected regular user. | No control found in the profile menu. |

All three approvals used a separate API session. These checks do not prove
that a client can approve another device. Infuse and the remaining OS and
device combinations have not been verified.

## Plezy library views

After sign-in, Plezy 2.26.0 requests `GET /Users/{userId}/Views`. With a
regular account allowed one movie library and one TV library, Jellyfin
12.4.0 returned HTTP 200 and byte-identical JSON from that URL and
`GET /UserViews`. GMS at `0397eda` returned 404 on the first URL.
The [HTTP tests](../apps/gms-server/tests/browse.rs) require the same
granted libraries, pagination and totals on both paths. A different user
ID in the path or query must fail. Application keys cannot select a user.

A fresh installation of Plezy 2.26.0 displayed both library names and
three films in Browse. It also requested `/Users/{userId}/Items/Latest`
once per library. GMS initially treated Latest as an item ID and returned
400. Jellyfin 12.4.0 returned identical 200 arrays here and on
`/Items/Latest` for the same regular account with each library as
`ParentId`. See [recently added items](reference/catalog.md#recently-added-items).

## Playback baseline

Plezy on X11 reported that its video plane requires Wayland before playback
could start. For the GMS check use Wayland with a virtual audio sink.
Continue Watching showed four minutes left on a movie and 24 minutes left
on a 32-minute MKV episode saved at eight minutes. Selecting the episode
on `0397eda` failed with “The server returned no playable media sources”.
The user-scoped item request returned 404 before any PlaybackInfo request.
Audio output, cross-client resume and hardware decoding remain unverified.

## Plezy media requests

The player also requested [media segments](reference/playback.md#media-segments).
The original GMS response was 404 on an episode without markers. Jellyfin
returned an empty page. The populated-marker checks use synthetic data.

With the same regular account, Jellyfin 12.4.0 returned identical JSON for
`GET /Users/{userId}/Items/{itemId}?Fields=MediaSources,MediaStreams` and
`GET /Items/{itemId}` for the synthetic 32-minute MKV. Both included a
file source, AVC video, default AAC audio at index 1 and the same two
streams at the top level. GMS omits physical paths. Fetching details
must not reserve a playback session.

Plezy 2.26.0 on Wayland requested this sequence from GMS. Each row
describes a separate check. All byte requests used the current session
without an Authorization header. Never record the credential values.

| Request | Expected result |
| --- | --- |
| Item Primary or Backdrop/0 with `api_key`, `maxWidth` and `maxHeight` | HTTP 200 on available art. Test images are solid gray. |
| Account-scoped episode detail, then POST PlaybackInfo | One source with a matching ID and container. |
| GET video stream with a byte range, `Static=true`, `ApiKey`, `DeviceId`, `Container` and `MediaSourceId` | HTTP 206 with original bytes. Accept the MP4 container list only for MP4. |

After adding detail support the initial MKV range returned 401. With URL
session handling the same app displayed the synthetic pattern at 8:00
and sought to the middle. Both ranges returned 206 and the image reads
returned 200. Start and stop initially returned 400. A read from a
separate session still showed 8:00 after the player stopped at 16:04.

The eight-minute MP4 initially failed with a 404. Plezy echoed the whole
`mov,mp4,m4a,3gp,3g2,mj2` value in the stream query. Accepting that exact
list for MP4 produced a 206 and the amber picture at the expected 4:00.
These two media tests used the same Plezy installation.

On the reference, the item and PlaybackInfo both advertised the full MP4
container list. The file inside the item's MediaSources used just `mp4`.
The 64×32 MP4 returned 38,600,000,000 ticks on the item. The 32×32 MKV
returned 19,200,000,000 ticks with `mkv` at both levels. Ordinary catalog
pages included duration and container without the dimensions.

The [video tests](../apps/gms-server/tests/playback/media_urls.rs) and
[image tests](../apps/gms-server/tests/posters/query.rs) cover byte
identity, missing or conflicting credentials, revocation and grant changes.

## Playback reports without PlaySessionId

Plezy 2.26.0 Linux sent `ItemId`, `MediaSourceId` and `PositionTicks` but
omitted `PlaySessionId` in its Direct Play reports, despite receiving an ID
in PlaybackInfo. On GMS 0.1.0 with PostgreSQL 19.0, resume the 32-minute
MKV at 8:00, seek to the middle, pause and exit. On the corrected server
start, progress and stop returned HTTP 204. The stop reported 9,630,000,000
ticks (16:03). The first `GET /UserItems/Resume` from a separate session
for the same account returned exactly that value. The MP4 remained at
2,400,000,000 ticks (4:00). Plezy displayed 16 minutes left on the episode.

After restarting GMS, a second Plezy installation signed in with Quick
Connect as the same user. The episode appeared first with 16 minutes
left. Its start report contained exactly 9,630,000,000 ticks. Pausing
and leaving at 16:04 produced 9,640,000,000 ticks without changing the
film. Handoff to Infuse remains open.

The [slot tests](../crates/gms-store/tests/slots.rs) cover
concurrent starts, expiry, an incorrect login, a superseded player and
explicitly identified streams. See the [limits of implicit matching](../docs/development.md#streaming-limits).
