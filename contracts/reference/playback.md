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

## Additional parts

Copy the generated Amber MP4 three times into a separate movie folder
named `Beacon (2026)`. Use the names `Beacon (2026) - part1.mp4` through
`Beacon (2026) - part3.mp4`. Refresh the library on the isolated 12.4.0
reference. Scan the same files into a separate GMS 0.1.0 container.
Register the [part order](../../docs/development.md#multi-file-movies)
explicitly on GMS. Both Linux arm64 servers ran in OrbStack.

- The movie had PartCount 3, one primary source and a two-second duration.
  `GET /Videos/{itemId}/AdditionalParts` returned a UTF-8 JSON page at
  index zero containing two Videos in file order. Each was named Beacon.
  Each ID matched its own MediaSource ID. The media type, VideoType,
  download permission, number of streams, runtime, container, width and
  height agreed with the reference.
- On both servers, item details and PlaybackInfo resolved a continuation.
  An additional part had no further parts. GMS served bytes 100–199 of
  both subsequent files with 206. The [HTTP tests](../../apps/gms-server/tests/playback/parts.rs)
  also mix MP4 and MKV so swapped files cannot pass by content equality.
- A regular user could pass their own user ID. On the reference a wrong
  user ID or malformed item ID returned 400. An absent session returned
  an empty 401 and an unknown UUID returned 404. Standalone movies,
  an episode and a series had empty pages. GMS hides physical paths and
  rejects a different user ID.
- GMS also served synthetic opening and closing markers for the primary
  file. Selecting Outro returned only the closing interval, from
  16,000,000 to 20,000,000 ticks. This check covered GMS alone.

The [database tests](../../crates/gms-store/tests/parts.rs) check
authorization, assignment order, collisions, alternate cuts and missing
files. The application key inventory must count the primary movie once.
A missing primary file hides the title even if its continuations remain.
Deleting the primary link or shortening the sequence retires the affected
links. A known part ID cannot skip a preceding over-limit file.
The reference recognized these names automatically. GMS needs an explicit
mapping. Automatic transitions in a player, progress across files, per-part
user data and the full set of optional Video fields remain unverified.

## Response comparison

Using the Beacon movie above, send each request with a regular viewer
and without credentials. For the file, download, additional parts and
media segment routes, use the valid ID, `wrong` and an absent UUID.
For the bandwidth probe use size 64, zero and `wrong`. The two servers
agreed on all 30 statuses. Each returned five 200s, six 400s, four 404s
and fifteen 401s. The signed-in error responses agreed on title, status
and the errors object. The complete file bodies matched byte for byte
across the two servers. Media type, length, disposition, timestamp and
byte-range support also matched for those transfers on the same mount.

The probe bytes are random. The media-segment pages intentionally differ
because only GMS has markers for Beacon. AdditionalParts comparison covers
the selected fields above. This matrix does not assert full API parity.

## HLS seek and track checks

Use the [eight-second movie](../media/README.md#hls-delivery-and-crash-isolation)
with the second AAC track selected. The [HTTP tests](../../apps/gms-server/tests/playback/hls.rs)
read PlaybackInfo, the returned media playlist, its initialization
section and the listed fragments. Two four-second fragments carry the
original AVC samples and the chosen late audio.

For the second-half check, request 65,000,000 ticks on the same play ID.
The preceding IDR is at six seconds. The new playlist points to a single
two-second fragment with two video frames and 62 AAC packets. The first
packet spans the keyframe at 5.992–6.024 s. A control requesting four
seconds failed the two-second span assertion. The corrected test keeps
one active slot, rejects the old URLs and frees the slot on stop.

## Matroska attachments

Use one synthetic Matroska episode in both servers. In order, add an
AVC track, SubRip and ASS tracks, a text attachment and two synthetic
font payloads. Add a French SRT sibling. The font identification rules
follow [Matroska attachments](https://www.rfc-editor.org/rfc/rfc9559.html#section-21)
and [font media types](https://www.rfc-editor.org/rfc/rfc8081.html#section-4.4).
The payloads test transport only. They are not renderable fonts.

| Check | Jellyfin 12.4.0 and GMS 0.1.0 |
| --- | --- |
| PlaybackInfo for the episode | Sky.ttf at 4 and Blue.otf at 5. Both include the zero codec tag. The sibling did not affect their indices. |
| GET /Videos/{videoId}/{mediaSourceId}/Attachments/{index} with a viewer grant | 200 for 4 and 5, respectively font/ttf and font/otf. Each 17-byte body matched the original. |
| Authenticated indices 0, 1 and 7 | 404 on both servers. GMS returned an empty body instead of a JSON error. |

GMS exposes only supported fonts, leaving the other attachment index
unused. It requires a login for every request. On GMS an anonymous
request returned 401. A signed-in viewer without a library grant got
an empty 404 for both the font and the subtitle. The
[episode regression](../../apps/gms-server/tests/playback/embedded_mkv.rs)
also checks HEAD, a mismatched source, a withdrawn grant and a replaced
file. The [parser tests](../../crates/gms-media/src/mkv/tests.rs) cover
unknown cluster sizes, unsupported entries, malformed labels and limits.

## Subtitle timing

The comparison used a 16-second episode with two embedded tracks and
one external SRT. The SRT contains Aurora at 2–3 seconds and Twilight
at 12–13 seconds. Resolve the advertised index on each server. Jellyfin
12.4.0 listed the French sibling at index 0 and GMS 0.1.0 at index 3.
GMS uses the video file's embedded indices first and keeps sibling
indices stable. Both embedded tracks delivered their distinctive text.
Jellyfin shifted the first embedded cues to zero and the second to ten
seconds in this fixture. GMS retained the Matroska start times of two
and twelve seconds. ASS serialization also differs. For a missing
index the reference returned plain text 500 and GMS an empty 404.
Neither returned a different subtitle.

For the sibling, 22 requests to the two Stream paths agreed on
status, media type and exact response bytes. Test GET and HEAD with
the [subtitle cases](../../apps/gms-server/tests/playback/subtitle_delivery.rs).
Append each suffix to `/Videos/{item}/{source}/Subtitles/{index}/`.

| Request suffix | Expected result |
| --- | --- |
| Stream.srt or 20000000/Stream.srt | Complete original SRT |
| Stream.vtt | Both cues in text/vtt with the original start times |
| 50000000/Stream.vtt | Twilight at 7–8 seconds |
| 20000000/Stream.vtt?startPositionTicks=50000000 | Same 7–8 seconds. The query overrides the path. |
| 50000000/Stream.vtt?copyTimestamps=true | Twilight at 12–13 seconds |
| 25000000/Stream.vtt?endPositionTicks=125000000 | Aurora at 0–0.5 and Twilight at 9.5–10.5 seconds. The upper bound selects cues without shortening them. |
| Stream.vtt?startPositionTicks=30000000 | Aurora at 0–0 and Twilight at 9–10 seconds. An end exactly at the start is included. |
| 140000000/Stream.vtt?addVttTimeMap=true | Header and timestamp map only, with MPEGTS 900000 and local time zero |

GMS supports the legacy index and format query fields within a source.
Conflicting item or source IDs yield 404. Bad timestamps, duplicate
parameters and invalid flags yield 400. PGS is available in its native
format only. GMS does not generate ASS from SRT.

An authenticated GET of `subtitles.m3u8?segmentLength=5` returned a
VOD playlist with segment durations 5, 5, 5 and 1 seconds. Both servers
used `application/vnd.apple.mpegurl`. GMS requires the authorization
header instead of including credentials in segment URLs. With credentials
removed, the playlists matched. All four WebVTT bodies matched byte for
byte. GMS returned 404 for another account without a grant and 401
anonymously for every segment. A missing length produced a JSON 400 on
both servers. The reference advertised segments for an unknown index.
GMS returned 404 before building the playlist.

Replacing Twilight with Midnight kept the sibling length at 82 bytes.
Without rescanning, both servers returned the new text in the original
SRT and the five-second WebVTT window. Swapping the two embedded
responses failed the text checks for the German SRT and English ASS.
GMS also checks that the timestamp map fits in the 8 MiB segment limit
before advertising the playlist.

## Subtitle management

Use a disposable administrator and a viewer, a single scanned episode
and read-only media. These checks used Jellyfin 12.4.0 and GMS 0.1.0.
On the reference, disable saving subtitles next to the media for the
upload test, then restore the setting. The default write to the read-only
directory failed with 500. GMS always saves imports in PostgreSQL.

| Operation | Observation |
| --- | --- |
| POST /Videos/{itemId}/Subtitles | Base64 of the 82-byte SRT with language ita, format srt and both flags false returned 204. The new external track delivered the original bytes. Jellyfin assigned index 1 and GMS used its reserved upload range. |
| DELETE /Videos/{itemId}/Subtitles/{index} | A viewer received 403. An administrator removed the new track with 204. GMS then returned 404 for the old URL and advertised the original tracks again. |
| GET /Items/{itemId}/RemoteSearch/Subtitles/{language} | With no provider both returned JSON 200 with an empty array, 404 for a missing episode and 400 for an invalid ID or isPerfectMatch value. |
| GET /Providers/Subtitles/Subtitles/{subtitleId} | An unknown result ID returned 500 on the reference and 404 on GMS. |
| POST /Items/{itemId}/RemoteSearch/Subtitles/{subtitleId} | The reference returned 204 for an unknown result without adding a track. GMS returned 404. |

Management requests require an administrator. The access checks covered
401 without a session and 403 with a viewer. Missing upload fields gave
400 with Format, Language and Data errors. A missing request media type
gave 415. Plain SRT in Data gave 500 on the reference and 400 on GMS.
GMS refuses to delete media siblings with 404. The episode, NFO and
sibling remained byte-identical after the tests.

The [GMS archive test](../../apps/gms-server/tests/playback/subtitle_search.rs)
uses a separate read-only share. An Italian result preview matched the
original file. Replacing Twilight with Midnight invalidated both preview
and import of the stale result with 404. A fresh search and POST returned
200 and 204. Playback delivered the replacement bytes. Deletion returned
204 and subsequent retrieval returned 404. The reference had no external
subtitle provider. A successful third-party download remains unverified.

## Fallback fonts

Test GET /FallbackFont/Fonts and GET /FallbackFont/Fonts/{name} with
the same two synthetic files as the attachment check. Jellyfin 12.4.0
and GMS 0.1.0 returned 401 anonymously and an empty authenticated list
before configuration. An unknown name returned an empty 200 on the
reference and 404 on GMS. With the font directory enabled, both listed
Blue.otf and Sky.ttf with 17 bytes each and UTC creation and modification
dates. Timestamp precision varied. The font/otf and font/ttf bodies
matched the files exactly. Restore the reference encoding settings after
the check. The [GMS font tests](../../apps/gms-server/tests/fallback_fonts.rs)
also cover HEAD and name validation.
