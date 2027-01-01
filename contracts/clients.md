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

## Playback baseline

Plezy on X11 reported that its video plane requires Wayland before playback
could start. For the GMS check use Wayland with a virtual audio sink.
Continue Watching showed four minutes left on a movie and 24 minutes left
on a 32-minute MKV episode saved at eight minutes. Selecting the episode
on `0397eda` failed with “The server returned no playable media sources”.
The user-scoped item request returned 404 before any PlaybackInfo request.
Audio output, cross-client resume and hardware decoding remain unverified.
