<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Bazarr subtitle notifications

## Test environment

The [built-in Jellyfin connection](https://wiki.bazarr.media/Additional-Configuration/Jellyfin/)
in [Bazarr 1.6.3](https://github.com/morpheus65535/bazarr/releases/tag/v1.6.3)
ran on an isolated Linux arm64 network with [Radarr and Sonarr](arr.md),
GMS 0.1.0 and PostgreSQL 19.0. The Bazarr image was LinuxServer
`v1.6.3-ls380`. Radarr reported version 7.1.2.11103 and Sonarr reported
4.0.20.3014. The test used Rust-generated movies and episodes and local
SRT uploads. There were no subtitle providers or production credentials.

For a replay, [register the services and the separate Bazarr key](../docs/development.md#bazarr).
Use the same media in all services. The managers each saw their own
`/data/library` tree. Bazarr mapped them to separate directories. GMS
mounted both read-only, with a different local root for the series.
The test observer recorded only method, route template, selected options,
response status and the category of the synthetic target. Keep tokens,
private paths and full traces out of reports.

## Connection and lookup

1. Test the connection and load the libraries in Bazarr. It sent a
   MediaBrowser authorization header with its token to `GET /System/Info`
   and `GET /Library/VirtualFolders`. Before those routes existed the
   connection failed. With a valid key the test passed and the selector
   showed one `movies` and one `tvshows` library. An invalid key returned
   no libraries and Bazarr reported a failed connection. Its own HTTP
   response was 200 in both cases. Check the success flag.
2. Select both libraries and turn on refreshes. The lookup was
   `GET /Items` with `ParentId` set to the library ID, `Recursive=true`,
   `IncludeItemTypes=Movie` or `Series`, `Fields=Path,ProviderIds` and
   the release year in `Years`. Matching took place in Bazarr.
   No search term or provider filter appeared on the wire.
3. In a separate control, give the movie the series' name while keeping
   the movie's TMDB ID and year. Bazarr still refreshed the movie ID.
   With missing or conflicting GMS provider IDs and matching names and
   years, this build retried the list without the year, then requested a
   library refresh. The documented name fallback did not identify an
   individual title in these runs. Restoring the provider IDs restored
   individual refreshes.

## Immediate changes

Upload a German SRT to a movie and an episode, replace it under the same
name with an equally long SRT, then delete it. Use the same one-second
cue with text `Guten Tag` and then `Gute Zeit`. Observe each step before
reading `PlaybackInfo` with an independent viewer session.

- For the episode, Bazarr requested `GET /Shows/{seriesId}/Episodes`
  with `Season=1` and `Fields=ProviderIds` before selecting an episode.
- Each operation, including the overwrite, generated a targeted
  `POST /Items/{id}/Refresh`. Metadata and image modes were
  `ValidationOnly` for the movie and `Default` for the episode.
  Both replacement flags were false. Each refresh returned 204.
- Before a viewer query, each file had exactly one reserved subtitle
  index. Neither media root's scan generation changed. Authenticated
  downloads matched the original and replacement bytes at the same
  URL. Deletion removed the track from the listing and the prior URL
  returned 404. Item IDs, source IDs, poster tags and the viewer's
  positions of four and eight minutes were unchanged.

## Async changes and recovery

Switch to Async and upload tracks to two distinct episode files and a
movie. Bazarr sent separate `POST /Library/Media/Updated` requests. Each
contained one `Modified` update with the exact title directory returned by
the lookup. There was no episode number in a series directory event.
The server resolves paths in its database and opens only mapped media.
It checks each distinct file of a matching series once per batch.

Before async handling was available the server returned 403 and Bazarr
requested `POST /Items/{libraryId}/Refresh` with both modes set to
`Default`. The library refresh picked up the changes. With async support
each update returned 204 without a library fallback. The viewer received
different expected German cues on episodes four and five, none on episode
three, and the expected movie cue. Deleting all three tracks removed
them from the listings. The media root scan generations stayed unchanged.

[HTTP regression tests](../apps/gms-server/tests/managed_notifications/subtitles.rs)
also cover a batch containing multiple changes and two seasons with an
episode numbered one. A new track on the second episode leaves the first
episode's URL and content unchanged. An ambiguous directory returns 409
without scheduling a change. An unknown directory returns 404. A library
refresh recovers matching changes without indexing another library.
[Storage tests](../crates/gms-store/tests/managed_lookup.rs) check
pagination, withdrawn files and episodes sharing one file.

These checks cover the notification and HTTP delivery paths. Rendering
and client-side caching in Infuse and Plezy require device tests.
