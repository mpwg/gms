<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# AV1 video adaptation and synchronization

Use the [three-picture Matroska sequence](av1-mkv.md). Authenticated
Direct Play must preserve the complete file, all three codecs and the
forced English WebVTT marker at 40–80 ms. A one-millisecond change to
the expected start must fail the comparison.

For the bounded conversion request 1920×1080 at 25 fps, limited BT.709,
AVC Constrained Baseline, 8 Mbit/s maximum batch average. The [AV1
source](av1.md) carries no chroma position. Both Matroska
[horizontal and vertical siting](https://www.rfc-editor.org/rfc/rfc9559.html#section-5.1.4.1.28.23)
must specify half-sample offsets (2, 2). Reject conflicting positions.
Average each 2×2 square on every plane with nearest rounding and ties up.

Decode all output pictures independently. At (480,270), (1440,270),
(480,810) and (1440,810) require the four source colors in their
specified order within four code levels per component. Preserve the
three presentation times, the six 20 ms Opus packets unchanged and the
40–80 ms caption. The subtitle has to cover the second frame and packets
2 and 3, counting from zero. A missing track, a short video read or a
timeline gap must prevent a successful result.

Run `cargo test --locked -p gms-media --test adaptation`. The output is
three elementary tracks in memory. Packaging and live negotiation remain
separate. The Opus check covers packet timing and bytes only.

With GMS 0.1.0, all twelve decoded panel centers had the exact expected
values. Timestamps were 0, 400000 and 800000 in 100 ns units. All six
Opus packets matched. The caption covered the second picture.
Run `cargo test --locked -p gms-server --test playback av1 -- --ignored`
against a disposable PostgreSQL cluster to compare the original 1531
bytes and the extracted cue over the authenticated HTTP routes.
