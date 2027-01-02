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
| /Items/{itemId}/Ancestors | Season, series, collection and root for an episode | itemId=wrong |
| /Items/Counts | One movie, one series, one episode, six items | isFavorite=invalid |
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

The [counts tests](../../apps/gms-server/tests/browse/counts.rs) include
the season and two library folders in the total. The reference returned
zero for all counts with `isFavorite=true` before any favorites were set.
GMS also checks that a second file does not create a second film and
that a revoked library contributes neither favorites nor folders.

The [ancestor tests](../../apps/gms-server/tests/browse/ancestors.rs)
check the bare array, nearest folder first. Movies and series start at
the collection. A season starts at the series. A library returns just
the user root. Folder media types are `Unknown`. An unknown ID returned
404. GMS uses a smaller set of folder fields and calls the root `Root`
where the English reference returned `Media Folders`.

## Personal library menus

On Jellyfin 12.4.0, give a regular account two libraries. Read
`/UserViews` and `/Users/{userId}/Views`. Save `OrderedViews` with
the TV library before Films and list TV under `MyMediaExcludes`.
Both endpoints omitted TV. Setting `includeHidden=true` returned TV
first. Repeated flags used the first value, and an empty or malformed
value gave 400 with an `includeHidden` error. Both routes returned
the complete menu with StartIndex zero even when asked for one item
starting at index one. GroupingOptions retained both libraries.

The [GMS tests](../../apps/gms-server/tests/browse/views.rs) check
that duplicate entries do not repeat libraries, excluded views never
remove a grant and including hidden views cannot restore a revoked
grant. On the GMS 0.1.0 container the menu returned just Films after
restart. Requesting hidden entries restored TV before Films.
Only the reference included a separate Playlists folder.

## Recently added items

The [Latest tests](../../apps/gms-server/tests/browse/latest.rs) use a
normal user session. The [Seerr tests](../../apps/gms-server/tests/seerr.rs)
exercise the separate application key route. Neither credential can grant
the other one's permissions.

On Jellyfin 12.4.0, `GET /Items/Latest` returned a bare JSON array with
the UTF-8 charset. With one episode and one older movie, the episode came
first. With two episodes of Harbor, the newer Noon and the older Sunset,
the default result contained one Series with `ChildCount` 2. Selecting
Episode had the same grouping. With a limit of one the result contained
only Noon as an Episode. With `groupItems=false`, both episodes appeared
separately. Explicit Series and Season requests omitted the group count.
The unplayed catalog returned an empty list for `isPlayed=true`. Setting
`enableUserData=false` removed the user object. An invalid limit returned
400 JSON and an anonymous request returned 401 with no body.

With a TV library as `ParentId`, the result was a Series without
`ChildCount` even with a single imported episode, two episodes or
`Limit=1`. The same single episode scoped to its series or season also
produced the series. Requesting only the Series type returned an empty
array in this grouping mode. Disabling grouping returned the individual
episodes by default. These checks cover Jellyfin 12.4.0 and the
[Plezy library route](../clients.md#plezy-library-views).

Mark one film and one episode played on each test server. In both
Jellyfin 12.4.0 and GMS 0.1.0, default settings hid both entries before
grouping. The ungrouped GMS result dropped from eight imports to six.
Setting `HidePlayedInLatest=false` showed both again. Explicit
`isPlayed=true` selected just those two and `false` omitted them
regardless of the preference. Disabling user data affected the response
fields only.

Excluding Films with `LatestItemsExcludes` left only episodes in the
global ungrouped feed. Querying the Films library directly still showed
its movies. Adding TV to `MyMediaExcludes` hid it from the library menu
without filtering episodes out of the recent list.

GMS orders imports by the newest available file, breaking ties by ID.
It checks access, available editions and played state before limiting
the selection. Multi-season grouping and equal timestamps on the
reference remain unverified.

## Filter choices and virtual folders

Use the three Films rows from [combined filters](#combined-filters) in
an isolated library. On Jellyfin 12.4.0 the following GET requests returned
200 JSON with a UTF-8 charset. Anonymous requests returned empty 401s.
The malformed inputs in the last column gave 400 JSON and named the field.

| Request | Successful read | Invalid input |
| --- | --- | --- |
| /Items/Filters | No choices at root. The Films parent gave Action, Drama and years 2025, 2026 | parentId=wrong |
| /Items/Filters2 | Two genres with the same IDs as the genre list | recursive=wrong |
| /Genres | Action and Drama. The Movie selection counted two films per genre | limit=wrong |
| /Genres/Drama | Genre with two movies and user data key Genre-Drama | userId=wrong |
| /Years | Movie selection gave 2025 and 2026 with a total of three | startIndex=wrong |
| /Years/2025 | Year with two movies and user data key Year-2025 | year=wrong |

Genre search for `am` selected Drama. Disabling the genre total returned
zero without hiding rows. Year paging applies to distinct years, while
the total counts items before grouping. With the Movie selection,
offset two yielded an empty page with a total of three. A descending
SortName request returned 2026 first. Adding the synthetic Harbor series
increased the 2025 child count from two to three. A valid but absent year
or genre name returned a virtual folder with zero children.

The [HTTP tests](../../apps/gms-server/tests/browse/facets.rs) also check
revocation and undetermined audio language on a recursive movie query.
GMS derives IDs from the server, folder kind and name. It excludes paths,
counts only supported titles, and uses the visible catalog for each read.
Unfiltered root totals can differ from the reference, which also counted
other objects. Tags, ratings, virtual folder favorites, full localized
language labels, external subtitle languages and complete DTO parity
remain open.

## Combined filters

The [GetItems contract](https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json)
and a separate offline 12.4.0 library provide these expected results.
Create copies of the synthetic Amber MP4 in separate movie folders.
Use local movie NFO files for the title, sort title, release date and
genres. Disable online fetchers. The test account can read Films only.
GMS takes the equivalent data from the configured library managers.

| Library | Title | Sort title | Year | Genres |
| --- | --- | --- | --- | --- |
| Films | Indigo | A | 2025 | Drama |
| Films | Azure | B | 2026 | Drama, Action |
| Films | Gold | C | 2025 | Action |
| Private | Hidden | AA | 2025 | Drama |

For `/Items?Recursive=true&IncludeItemTypes=Movie`, append these parameters.
All successful responses returned 200 JSON with the UTF-8 charset.

| Parameters | Page | Total |
| --- | --- | --- |
| SortBy=SortName&SortOrder=Ascending&Limit=2 | Indigo, Azure | 3 |
| SortBy=SortName&SortOrder=Ascending&Limit=2&StartIndex=2 | Gold | 3 |
| SortBy=SortName&SortOrder=Descending | Gold, Azure, Indigo | 3 |
| Genres=Drama&Years=2025 | Indigo | 1 |
| Genres=Drama%7CAction&Years=2027,2025&SortBy=SortName | Indigo, Gold | 2 |
| Genres=Action&Years=2026&StartIndex=9 | Empty | 1 |

Repeated years and genres gave the same union within each filter.
The Drama ID from the genre list selected Indigo and Azure. Combining
that ID with the name Action selected Azure. Combining it with year 2025
selected Indigo. A valid unknown ID selected no movie. Jellyfin 12.4.0
accepted comma-separated and repeated `genreIds`. A malformed token was
ignored. A pipe between an ID and `wrong` made the entire token invalid.
GMS also checks that different spellings of a genre such as Straße and
STRASSE keep one ID when new titles arrive.

An invalid year returned 400 with a plain text error. Lists included
the production year. Requesting `Fields=SortName,Genres` added both
fields. The movie sort keys were lowercase. Additional title fixtures
verified English article removal, accents and zero padding, including
Moon 7 before Moon 11. In a separate synthetic show the season key
was `0002` and the episode key was `002 - 0003 - Sunset`.

The [HTTP tests](../../apps/gms-server/tests/browse/selection.rs)
check the two pages, combined filters, selected fields, header and
invalid year. Only the primary SortName order is implemented here.
Other sort fields, configurable language rules and complete field
parity remain unverified.

For `/Items/Suggestions`, a Movie type filter selected movies and a
Video media type selected movies and episodes. A one-entry limit on
a two-entry selection gave a count of one by default and two with
`enableTotalRecordCount=true`. Invalid start indexes returned 400 with
JSON validation errors. The anonymous result was an empty 401.
GMS uses catalog order for the four supported item kinds. The
[GMS permission tests](../../apps/gms-server/tests/browse/suggestions.rs)
require both suggestions and next episodes to respect current grants
on every request. Suggestion ranking and ordering parity remain open.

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
