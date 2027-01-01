<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Item artwork

Use the [Jellyfin 12.4 API](https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json)
with two synthetic movies, Indigo and Azure. These observations use
the unmodified 12.4.0 Linux arm64 server. The [fixture generator](../../apps/gms-server/tests/support/images.rs)
constructs grayscale PNG and JPEG data in Rust.

## Replacement and removal

With an administrator session, POST the Base64 text of `gray(16)` and
`gray(239)` to the two `/Items/{id}/Images/Primary` URLs. Set the content
type to `image/png`. Both calls returned 204. Both GETs matched the
original bytes. Upload `gray(128)` to the first URL with index `/0`.
After the 204, only Indigo changed. Azure retained its original bytes.

POST the Base64 text of `jpeg()` as `image/jpeg` to Indigo's Backdrop.
GET at index zero returned the original JPEG. DELETE Backdrop at index
zero and Primary without an index. Both returned 204, including repeats.
The metadata list became empty. Azure still had its poster.

The [GMS edit tests](../../apps/gms-server/tests/posters/edit.rs) also
exercise revocation during upload, size limits and provider fallback.
GMS removes only a manual selection. An existing provider can become
visible again. GMS rejects an empty body and a nonzero index for a
single-image write. Do not send raw image bytes to this endpoint.
The separate GMS administration endpoint accepts binary data.

## Selection and validation

| Request on the reference | Observation |
| --- | --- |
| GET /Items/{id}/Images | 200 JSON array, Primary before Backdrop. Both include size, dimensions and tag. Only Backdrop has ImageIndex 0. |
| GET or HEAD Primary with or without /0 | 200, image/png, 70 bytes for the one-pixel image. HEAD has no payload. |
| GET or HEAD Primary/1 | 404, no replacement image |
| GET Primary with imageIndex=1 | 404 |
| GET or POST an image with an invalid itemId | 400 JSON field error |
| GET, POST or DELETE with imageIndex set to wrong in the path | 400 JSON field error |
| GET with invalid maxWidth or quality | 400 JSON field error |
| POST or DELETE with or without /0 and no session | Empty 401 |
| GET the image list without a session | Empty 401 |

The public original-image route of the reference accepts anonymous reads.
GMS requires a session and uses private, non-cacheable responses for
library images. GMS omits physical file paths and BlurHash and returns
the same generic 404 for absent and inaccessible items.

[GMS HTTP tests](../../apps/gms-server/tests/posters.rs) and
[PostgreSQL tests](../../crates/gms-store/tests/artwork.rs) use a 16 by
8 pixel PNG of 204 bytes to detect transposed dimensions. Metadata and
selected image tags change together. A 137-byte backdrop survives a
poster replacement. A grant change hides both types and the metadata.
The database reads the selected images and grant in one snapshot.
Older rows without dimensions are inspected on demand. Invalid legacy
headers are skipped when listing metadata.
