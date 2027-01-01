<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Resume across devices

The [movie generator](../../xtask/src/bin/long_movie.rs) produces a
64-minute, 20-second MP4 with silent AAC LC audio and H.264 video.
Colour changes every ten seconds. Green starts at the 32:10 stop
position. Each change starts with an independently decodable frame.

Use the [reference setup](README.md) with a separate Compose project and
configuration. Keep this film out of the two-title baseline libraries.

```sh
mkdir -p 'target/reference/media/ClientTest/Interval (2026)'
cargo run --locked -p xtask --bin long_movie -- 'target/reference/media/ClientTest/Interval (2026)/Interval (2026).mp4'
docker --context orbstack compose -p gms-client-probe -f contracts/reference/compose.yaml up -d --wait
```

1. In the new reference, create a movie library at `/fixtures/ClientTest`
   with online providers disabled. Sign in on the first device. Confirm the
   movie has two streams and a duration of 38,600,000,000 ticks.
2. Read PlaybackInfo, retain the returned source and play session, and
   fetch the original with `static=true`. Report start at zero, progress
   and stop at 19,300,000,000 ticks using the same account, device, item,
   source and session. Read `/UserItems/Resume` immediately.
3. Restart the reference and sign in as the same user on a second device.
   Record the first resume response. Give a separate viewer no library
   grants and check that its catalog and resume list are empty.

## Observed HTTP results

Jellyfin 12.4.0 on Linux arm64 identified 64 × 32 H.264 at one frame per
second and mono AAC at 32 kHz. All 1,731,124 bytes matched the original.
The three playback notifications returned 204. Both resume reads returned
200, the original item and exactly 19,300,000,000 ticks with `Played=false`.
The restricted account saw zero entries in both lists.

The [GMS tests](../../apps/gms-server/tests/playback.rs) use a fresh router
with the same PostgreSQL database and a second device session. Require
the exact confirmed position on the first read. The negative control
withholds the resume response after a successful original-file transfer.
It must identify the missing GET by name. Run the tests on a disposable
cluster as described in the [development guide](../../docs/development.md).

```sh
cargo test --locked -p xtask --test long_movie
cargo test --locked -p gms-server --test playback -- --ignored interval_
```

These are API checks. No player seek tolerance, decoder support or client
handoff can be inferred from them. The Infuse and Plezy acceptance runs
in [#6](https://github.com/mpwg/gms/issues/6) remain open.

## Return from a TV episode

Keep the first two sessions. Generate an episode with the
[Matroska generator](../../xtask/src/bin/long_episode.rs).

```sh
mkdir -p 'target/reference/media/ClientShows/Quartz (2026)/Season 01'
cargo run --locked -p xtask --bin long_episode -- 'target/reference/media/ClientShows/Quartz (2026)/Season 01/Quartz (2026) - S01E01.mkv'
```

Add a shows library at `/fixtures/ClientShows` with online providers
disabled. On the second device, repeat the original-file transfer and
playback sequence for the episode. Stop at 16:00, the start of the
four-second magenta interval. Read resume with `mediaTypes=Video` and
Next Up on the first device.

Jellyfin 12.4.0 recognised a 32-minute episode with 32 × 32 H.264 at one
frame per second and mono AAC at 32 kHz. All 1,382,640 bytes matched.
Start, progress and stop returned 204. Resume returned the episode at
9,600,000,000 ticks followed by the unchanged movie at 19,300,000,000.
Both were halfway through and unwatched. Next Up returned the episode.
With `enableResumable=false` the list was empty. With only
`enableTotalRecordCount=false` the episode remained and the count was zero.

```sh
cargo test --locked -p xtask --test long_episode
cargo test --locked -p gms-server --test playback -- --ignored episode_resume_
```

## Playback history

On Jellyfin 12.4.0, a new viewer of Interval reported the following
sequence. Check `GET /UserItems/{itemId}/UserData` after each step.

| Action | PlayCount | Played | Position | Favorite |
| --- | ---: | --- | --- | --- |
| Initial read | 0 | false | 0 | false |
| Start | 1 | false | 0 | false |
| Progress and stop at 50% | 1 | false | 32:10 | false |
| Mark favorite and watched | 1 | true | 0 | true |
| Start again | 2 | true | 0 | true |
| Progress and stop at 50% | 2 | true | 32:10 | true |
| Mark unwatched | 0 | false | 0 | true |

`LastPlayedDate` appeared on start and disappeared on the final reset.
`PlayedPercentage` was 50 at the midpoint and absent at zero. The
[HTTP tests](../../apps/gms-server/tests/user_data.rs) also repeat start
notifications to ensure that a single playback only counts once.

When upgrading an old GMS database, the exact start times of past
playbacks are unavailable. The migration uses the last recorded activity
after a manual reset and leaves dates unknown for marks without activity.
It uses the recorded file duration to distinguish early stops from
completed views. An already deleted session cannot be reconstructed.

## Playback and personal data errors

The same reference returned empty 401 responses for anonymous calls to
all five playback and six personal data operations below. JSON success
and validation responses used `application/json; charset=utf-8`. Ignore
the request-specific trace ID when comparing validation errors.

| Request | Valid session and input | Invalid or absent input with a session |
| --- | --- | --- |
| GET /UserItems/Resume | 200, video positions as above with `mediaTypes=Video` | 400, invalid `limit` |
| POST /Sessions/Playing | 204, count increased | 400, empty body and `playbackStartInfo` |
| POST /Sessions/Playing/Progress | 204, position advanced | 400, empty body and `playbackProgressInfo` |
| POST /Sessions/Playing/Stopped | 204, midpoint retained | 400, empty body and `playbackStopInfo` |
| POST /Sessions/Playing/Ping | 204, same playback | 400, missing `playSessionId` query field |
| GET /UserItems/{id}/UserData | 200, current viewer's state | 400, invalid `itemId` |
| POST /UserItems/{id}/UserData | 200, favorite set and unwatched | 400, invalid `itemId` or empty JSON body and `userDataDto`. Missing content type and body gave 415. |
| POST /UserFavoriteItems/{id} | 200, favorite true even on repeat | 400, invalid `itemId` |
| DELETE /UserFavoriteItems/{id} | 200, favorite false | 400, invalid `itemId` |
| POST /UserPlayedItems/{id} | 200, played true and count one | 400, invalid `itemId` |
| DELETE /UserPlayedItems/{id} | 200, played false and count zero | 400, invalid `itemId` |

Use the literal `wrong` in the item path with otherwise valid input.
An absent JSON body has an empty-key error as well as a required field.
For Ping, request a fresh play session and send its identifier after
start and before stop. The three calls returned 204 and one play was
recorded. GMS tests also require denied writes to leave state unchanged.
The resume comparison covers video results. Unfiltered series and season
entries and every possible query option are outside this comparison.

## Filters on the two video positions

On Jellyfin 12.4.0, `mediaTypes=Video` returned Quartz then Interval.
Including Movie or excluding Episode returned Interval alone. An explicit
Movie inclusion still won with a Movie exclusion in the same request.
Comma-separated and repeated fields both selected multiple kinds. Asking
for Season under Video or Audio alone produced an empty page. The unknown
kind Document left both videos visible. A page at offset one with limit
one contained Interval and reported two matches. A zero limit preserved
the total. Even with `enableTotalRecordCount=false` this endpoint reported
two. Next Up handled the count flag differently.

An invalid integer in `limit`, `startIndex` or `imageTypeLimit` returned
400 with the offending value in the matching field. Negative limits and
offsets are a known difference. Jellyfin accepted minus one in both
cases and GMS rejects negative page bounds. Without a media type filter,
the reference also returned the season and series after the two videos.
The current GMS list contains playable items only.
