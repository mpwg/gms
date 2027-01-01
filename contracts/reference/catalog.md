<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Catalog and original-file requests

Use the [two-title reference](README.md) with the synthetic All account.
The observations below are from Jellyfin 12.4.0 on Linux arm64.
Compare IDs within each run. Ignore machine names, timestamps, generated
trace IDs and local paths. Never put a session token in a recorded URL.

## Catalog

These GET requests returned 200 JSON with a UTF-8 charset. Missing
sessions returned an empty 401. With a session the listed invalid inputs
returned 400 JSON with the named field under `errors`.

| Request | Successful read | Invalid input |
| --- | --- | --- |
| /Items | Recursive Movie and Series search for Amber returned one movie | limit=invalid |
| /Items/{itemId} | The same movie ID and type | itemId=wrong |
| /Library/MediaFolders | Two collection folders and a playlist folder | isHidden=wrong |
| /Search/Hints | Amber returned one movie hint | Omitted searchTerm |
| /Shows/{seriesId}/Episodes | One episode | seriesId=wrong |
| /Shows/{seriesId}/Seasons | One season | seriesId=wrong |
| /Shows/NextUp | Empty page with no episode in progress | limit=invalid |
| /Shows/Upcoming | Empty page for this library | limit=invalid |
| /Items/Root | UserRootFolder | userId=wrong |
| /UserViews | Two collection folders | userId=wrong |
| /UserViews/GroupingOptions | Array with two entries | userId=wrong |

Use the separate [Interval library](resume.md) for poster checks. Upload
the [synthetic 70-byte PNG](../../apps/gms-server/tests/posters.rs)
as a primary poster. Both GET and HEAD on `/Items/{itemId}/Images/Primary`
returned 200 with `image/png` and length 70. GET matched the file. HEAD
had no payload. With `wrong` in the item path both methods returned 400.
GET named `itemId` and HEAD omitted the body.

GMS lists movie and show libraries. It omits the extra playlist folder.
The [catalog tests](../../apps/gms-server/tests/browse.rs) cover two
first episodes in separate seasons, filtered totals and a restricted
account. GMS requires a session and a current library grant for every
poster and stream. The access policy differs from the reference.
Test denied requests against synthetic GMS data. Missing and forbidden
items must reveal the same information.

## Original files

On both titles GET and POST to `/Items/{itemId}/PlaybackInfo` returned
200 JSON. POST specified the source ID from GET. Both results included
the original size, H.264 video, a duration of 20,000,000 ticks and Direct
Play support. GMS omits filesystem paths and advertises transcoding as
unavailable. The reference reported transcoding support.

Read each stream with `static=true` and the selected media source ID.
Test both `/Videos/{itemId}/stream` and the same path with the file
extension. Amber was 75,029 bytes of `video/mp4`. Blue was 74,988 bytes
of `video/x-matroska`. Each response advertised byte ranges and the
corresponding media type. Let N be the original byte count.

| Request | Status | Expected payload and headers |
| --- | ---: | --- |
| HEAD | 200 | Empty body and length N |
| GET | 200 | Identical file and length N |
| GET bytes=512-1023 | 206 | 512 original bytes and `Content-Range: bytes 512-1023/N` |
| GET bytes=100-199 | 206 | 100 original bytes and `Content-Range: bytes 100-199/N` |
| GET starting at N or N + 1 | 416 | Empty body, length zero and `Content-Range: bytes */N` |

Each of the six methods with a session and `wrong` in the item path
returned 400. JSON identified `itemId` except on bodyless HEAD. Without
a session, those malformed requests returned 401 for PlaybackInfo and
400 for the four stream methods. GMS checks the session first on all six.

The [HTTP tests](../../apps/gms-server/tests/playback.rs) compare bytes,
substitute a different source, revoke access and replace a file before
rescan. A separate [stream test](../../apps/gms-server/src/direct/tests.rs)
drops a response after the first frame, checks release of the file lock
and reads a new byte range. These checks do not require a transcoder.
