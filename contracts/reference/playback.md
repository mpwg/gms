<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Playback requests

Use the [long movie and episode](resume.md) on unmodified Jellyfin
12.4.0 for Linux arm64. Sign in as a regular user with access to both
libraries. Only use generated files. The [12.4.0 schema](https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json)
defines the field names. The values below come from HTTP requests.

## Media segments

[Plezy 2.26.0](../clients.md) requested `GET /MediaSegments/{itemId}`.
For Interval and Quartz the reference returned HTTP 200 with
`application/json` and UTF-8. Both clips lacked markers.

```json
{"Items":[],"TotalRecordCount":0,"StartIndex":0}
```

The same response followed filters for `Intro,Outro`, lower case names,
repeated `includeSegmentTypes` keys and individual numbers 0 through 5.
An unauthenticated request returned an empty 401. An unknown UUID
returned 404. A malformed item ID returned 400 with `errors.itemId`.
Empty, out-of-range and unrecognized filters returned 400 with
`errors.includeSegmentTypes`. A malformed list rejected the entire field.

The [GMS tests](../../apps/gms-server/tests/playback/segments.rs) use
synthetic intro, recap and credits ranges in 100 ns ticks. They check
IDs, chronological order, filters and revoked grants. The [store tests](../../crates/gms-store/tests/media_segments.rs)
cover atomic replacement, alternate cuts and a shortened runtime.
The association of numbers with names follows the schema order. That
mapping and populated markers still need a reference with known ranges.
No automatic detection or browser editor is available.

## Bandwidth probe

`GET /Playback/BitrateTest` returned HTTP 200 and
`application/octet-stream` with fresh bytes. A range request for ten
bytes with `size=80` still returned a full 128-byte body. Two 64-byte
responses differed. Without a session the server returned an empty 401.

| Requested size | Observed bytes |
| --- | ---: |
| 1, 5 or 16 | 16 |
| 17 | 32 |
| 200 | 256 |
| 512 | 512 |
| 4097 | 8192 |
| 102400 or omitted | 131072 |
| 48 followed by a second size of 82 | 64 |

A blank size, malformed integer, zero, negative number or 100000001
returned 400 with `errors.size`. The [HTTP tests](../../apps/gms-server/tests/bitrate_test.rs)
check the observed sizes and errors. The largest valid GMS request
advertises 134217728 bytes. Only the length and first frame were checked
at this boundary. The reference was not asked for a maximum-sized body.

## Original file and download

The regular Jellyfin account reported `EnableContentDownloading=true`.
Both `GET /Items/{itemId}/File` and `GET /Items/{itemId}/Download` sent
`Accept-Ranges: bytes`, a modification timestamp and the original bytes.

| Selection | Status | Media type | Bytes checked against the generated file |
| --- | ---: | --- | --- |
| Interval, whole movie | 200 | video/mp4 | All 1,731,124 bytes |
| Quartz, bytes 100–199 | 206 | video/x-matroska | 100 bytes at offset 100 of 1,382,640 |

Only Download added a Content-Disposition header. It included an ASCII
filename and a percent-encoded UTF-8 parameter. Neither contained the
parent directory. Both routes returned an empty 401 to an anonymous
caller, a 400 naming `itemId` for a malformed ID and a 404 for an
unknown UUID with a session.

The [GMS tests](../../apps/gms-server/tests/playback/original.rs)
also exercise restricted accounts, a replaced file, UTF-8 and a stalled
transfer. Both endpoints require header authentication and the current
download grant. Removing that grant initially failed to interrupt a
stalled transfer at renewal. After the fix the next read at 31 seconds
failed and released the lease. A parallel playback originally stopped
with it. Isolating downloads from progress reports and playback leases
keeps that player running. With an account limit of one, a download
permits more ranges but blocks a new player. A client allowed to stream
original video can still save the bytes.

## Video playback policy

Use a regular viewer and the generated two-second AVC movie with a
separate administrator. Disable Direct Play, Direct Stream and video
copy. Request HLS with fragmented MP4, H.264 and AAC in PlaybackInfo.
The reference used a copy of Amber named Indigo in the
[separate film library](catalog.md#combined-filters).

| Server | Account update and readback | PlaybackInfo and effect |
| --- | --- | --- |
| Jellyfin 12.4.0, default server settings | Administrator posted the full policy with `EnableVideoPlaybackTranscoding=false`, then restored the original policy with the flag true. Both writes returned 204. Both GETs of Users/Me returned 200 and the expected flag. The final policy matched the initial document. | With the flag true, HTTP 200 advertised HLS. The master and media playlists returned 200. The initialization section contained AVC and the single two-second segment contained moof and mdat. Only the enabled run fetched media. |
| GMS 0.1.0, server video conversion disabled | Administrator posted the single account flag set to true. Before support this returned 400. It now returns 204 and Users/Me reports true. The server setting remains false. | HTTP 200 with NoCompatibleStream, an empty source list and no playback ID. No worker connection, playback session or stream slot. |

The [policy test](../../apps/gms-server/tests/playback/hls.rs) listens
on a private worker socket. No video encoder is implemented in the GMS
worker. The current negotiation declines requests with both direct modes
disabled before a worker can run. This checks the observed outcome only.
Repeat the test with a capable worker when one is available.
The 12.4.0 ServerConfiguration and EncodingOptions schemas expose no
matching global switch. The reference run checks account policy and the
enabled HLS flow only. It cannot verify an equivalent server-wide veto.

## Live GMS checks

A separate Linux arm64 GMS 0.1.0 container used a disposable PostgreSQL
19.0 database and read-only synthetic media in OrbStack. The regular user
retained positions of 4:00 and 16:04 across the upgrade. Each of File,
Download and Direct Play returned the same complete 1,643,011-byte MP4
and 1,382,640-byte MKV. Each also returned HTTP 206 with exactly bytes
100–199. Both unmarked items returned empty segment pages and the default
bandwidth probe returned 131,072 bytes.

The administrator enabled video conversion for this account and disabled
downloads in one request. The regular session saw both flags immediately.
The server setting stayed off. The forced HLS request above returned 200
with NoCompatibleStream. The playback session count did not increase.
Both file endpoints returned empty 403s while Direct Play still sent the
requested range. Restoring the previous policy returned 204. A separate
read matched the original policy and the same Download request returned
206 again.
