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
