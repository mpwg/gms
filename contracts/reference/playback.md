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
