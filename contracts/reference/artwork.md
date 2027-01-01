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

## Resizing and conversion

On Jellyfin 12.4.0, use the same 16 by 8 PNG as the primary image and
compare GET and HEAD. The following dimensions are measured in pixels.

| Query | Width | Height |
| --- | ---: | ---: |
| maxWidth=8&maxHeight=8 | 8 | 4 |
| maxHeight=2 | 4 | 2 |
| maxWidth=7 | 7 | 4 |
| maxWidth=5 | 5 | 2 |
| width=8&height=8 | 8 | 8 |
| width=8&height=8&maxWidth=5 | 5 | 5 |
| maxWidth=8&maxHeight=3 | 6 | 3 |
| width=32&height=2 | 16 | 1 |
| maxWidth=6&format=Jpg | 6 | 3 |
| maxWidth=64 | 16 | 8 |
| maxWidth=1 | 16 | 8 |

The last case would round the height to zero. The reference sent the
original file. The long suffix `/0/abc/Png/8/8/0/0` gave the same PNG
as the first query. Invalid maxWidth and format path components produced
400 with a field error. The reference uses Jpg for JPEG conversion.
Webp returned a WebP image.

[Variant tests](../../apps/gms-server/tests/posters/variants.rs) check
the decoded dimensions and content type. The content length of HEAD
must match the actual GET payload on the same server. Compressed bytes
can differ across implementations. [Encoder tests](../../apps/gms-server/src/posters/render.rs)
also check RGB values, alpha preservation, JPEG quality and resource limits.

GMS uses the Rust image library with only the JPEG, PNG and WebP features.
The original file remains unchanged. Raster conversion uses two blocking
tasks at most. Library access is checked when the selected source is read.
No cache persists a previous user's conversion. Progress overlays, blur,
fill, other output formats and pixel parity with the reference renderer
remain unverified. GMS rejects zero and negative requested dimensions.
