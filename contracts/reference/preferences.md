<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Ratings and display preferences

These cases use the [12.4 API](https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json)
and an unmodified Jellyfin 12.4.0 Linux arm64 server. Create two accounts
with access to the same test movie. Use a fresh view and an authenticated
session for each account. Infuse and Plezy below are client names in HTTP
requests. This comparison does not exercise the applications.

All four operations returned an empty 401 response without a session.
Successful JSON reads, rating changes and validation errors used
`application/json; charset=utf-8`. Ignore the request-specific trace ID.

| Operation | Normal response | Invalid input with a session |
| --- | --- | --- |
| POST /UserItems/{itemId}/Rating | 200 with personal data | 400 for malformed itemId or likes, 404 for an unknown UUID |
| DELETE /UserItems/{itemId}/Rating | 200 with personal data even when repeated | 400 for malformed itemId, 404 for an unknown UUID |
| GET /DisplayPreferences/{id} | 200 with the account's settings | 400 for a missing client or invalid userId |
| POST /DisplayPreferences/{id} | 204 with no body | 400 for a missing client, invalid sort order or malformed body, 415 without a media type |

## Ratings

On Indigo, send `likes=true` as A and `likes=false` as B. The responses
contained Likes and Rating with values true and 10 for A, false and 1 for
B. Delete A's rating. Read `/UserItems/{itemId}/UserData` with both sessions.
Both fields disappeared for A and B kept the original pair. POST without
likes also cleared a rating.

GMS checks the [HTTP projections](../../apps/gms-server/tests/user_data.rs)
and [store transactions](../../crates/gms-store/tests/user_data.rs) with
PostgreSQL 19.0. Rating a watched favorite preserves its play count and
halfway position. Clearing an unrated item leaves its history empty.
Withdrawing a grant while a write waits on another transaction prevents
a hidden change to a favorite or rating.

## Views

1. Read a view using `client=Infuse`. Initial sorting was SortName and
   Ascending. The image dimensions were 250 by 250. Skip lengths were
   30000 and 10000 milliseconds.
2. As A, set DateCreated and Descending, enable RememberSorting and
   ShowSidebar, disable ShowBackdrop and select Vertical scrolling. Add
   `Example` with value `paper` in CustomPrefs. POST the edited JSON to
   the same URL. Read the updated values as A. B still saw the defaults.
   Changing the view, switching to Plezy or using lowercase infuse also
   gave independent settings.
3. Save an empty object. The stored defaults use 15000 milliseconds
   in both directions. CustomPrefs values 17, -2, 1.25, true and false
   returned as text. Null stayed null. A nested object or array under
   layout produced a 400 with a field error at `$.CustomPrefs.layout`.
   The previous settings were intact.
4. In GMS, a regular account trying to read or change another account's
   settings gets an empty 403. The owner still sees the previous values.
   This last check covers GMS only.

[HTTP tests](../../apps/gms-server/tests/browse/display_preferences.rs)
cover named and UUID views. [Database tests](../../crates/gms-store/tests/display_preferences.rs)
check competing writes, invalid records, account deactivation and deletion.
The account, case-sensitive client name and view ID form the relational key.
SQLx reads and replaces the view settings as a single typed JSON value.

GMS reports the failing field without reproducing runtime-specific decoder
messages. Arbitrary numeric ratings, every client-specific setting and
cross-account reference behavior remain outside these observations.
