<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Collections and playlists

Use a disposable Jellyfin 12.4.0 server with the three films from the
[filter comparison](catalog.md#combined-filters). Let A be Indigo, B Azure
and C Gold. Use a fresh private video playlist and a separate collection.
Each user needs a session and access to the three movies. Use an admin
session to change collections. Do not copy tokens or server-specific IDs
into test fixtures.

The [12.4 API description](https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json)
defines the routes. The observations below are from HTTP requests to the
unmodified Linux arm64 server. The linked GMS tests run locally with
PostgreSQL 19.0. They require no external media server.

## Operation checks

All 15 operations below returned empty 401 responses without a session.
Successful reads and creation results used `application/json; charset=utf-8`.
Successful changes returned 204 with no body. In the table P is a playlist
ID, U a user ID, and S a collection ID.

| Request | Successful result | Invalid input on the reference |
| --- | --- | --- |
| POST /Playlists | 200 and a new ID from a JSON body or URL parameters | JSON missing Name gave 400 and a message under `$` |
| POST /Playlists/P | Name and public flag changed, null Ids preserved the two entries | Malformed P gave 400 |
| GET /Playlists/P | Ordered ItemIds, OpenAccess and Shares | Malformed P gave 400 |
| POST /Playlists/P/Items | Insert C at position 1 | Malformed P gave 400 |
| DELETE /Playlists/P/Items | Removing C twice left A and B | Malformed P gave 500 |
| GET /Playlists/P/Items | Start index 1 and limit 1 selected B out of two | Invalid limit gave 400 |
| POST /Playlists/P/Items/C/Move/0 | C moved to the front | Invalid newIndex gave 400 |
| GET /Playlists/P/Users | An array of shares | Malformed P gave 400 |
| GET /Playlists/P/Users/U | The owner has CanEdit | Malformed P gave 400 |
| POST /Playlists/P/Users/U | An existing share changed to CanEdit | Malformed P gave 400 |
| DELETE /Playlists/P/Users/U | 204, follow-up state not equivalent to GMS | Malformed P gave 400 |
| POST /Collections | 200 and a new ID with A, also accepted an empty set | Malformed initial member ID gave 500 |
| POST /Collections/S/Items | Repeating B produced only one membership | Malformed S gave 400 |
| DELETE /Collections/S/Items | Removing A left just B | Malformed S gave 400 |
| GET /Items/B/Collections | One BoxSet with name, ID, folder flag and PremiereDate display order | Malformed B gave 400 |

Invalid path and paging fields on the 400 responses used JSON validation
errors. GMS returns 400 for malformed UUIDs on creation, movement and
removal even where the reference returned 500 with a plain text error.
A missing playlist read returned a JSON string and 404. Adding a valid
unknown ID to a collection returned 400 with a plain text error. Missing
or malformed IDs on the add request made no change.

## Read after writing

1. **Order.** Create P with A, B and C. Move C to index zero and read
   C, A, B. Insert C again at position one. Both occurrences report the
   media ID as PlaylistItemId. Delete that ID and read A, B. Repeat the
   delete and confirm the same order. GMS moves the first visible
   occurrence when an item appears more than once.
2. **Sharing.** Create a second playlist with A, B and C and a share with
   CanEdit false. The reader can list the three films. Removing A as
   this reader returned an empty 403. The owner still saw A, B and C.
   GMS additionally checks separate played and favorite state, revocation
   of library access, hidden entries and competing edits. A playlist
   share never grants access to the underlying library.
3. **Membership.** Add B twice to a collection containing A. The collection
   parent listed A and B once each. Remove A, then check the parent and
   the collection list for each film. Only B belongs to the collection.
   Both movies remain available.

[Playlist requests](../../apps/gms-server/tests/browse/playlists.rs) and
[collection requests](../../apps/gms-server/tests/browse/collections.rs)
exercise the HTTP handlers. The [playlist store tests](../../crates/gms-store/tests/playlists.rs)
and [collection store tests](../../crates/gms-store/tests/collections.rs)
cover transaction and visibility rules.

GMS checks the requested share explicitly and revokes it on deletion.
Treat the full share lifecycle as a compatibility difference. The
collection DTO omits derived dates, image fields and aggregate user data.
Nested collections, automatic discovery in every client view and full
field parity remain unverified.
