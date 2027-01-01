<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# HEVC Main 10 test pictures

The [fixture generator](../../crates/gms-media/tests/hevc_vectors/mod.rs)
creates original Annex B access units in memory. All source samples are
synthetic. The decoder receives only the compressed bytes. The expected
panels, picture order counts (POCs) and simulated container presentation
timestamps (PTSs) are available separately.

## Expected output

`main10()` returns the IDR alone. `reordered()` returns three access units
in the following **decoding order**. Each row gives the ten-bit
(Y, Cb, Cr) values for four vertical panels from left to right.

| Slice | POC | PTS (ms) | Panel 1 | Panel 2 | Panel 3 | Panel 4 |
| --- | ---: | ---: | --- | --- | --- | --- |
| IDR, I | 0 | 120 | 400, 480, 523 | 401, 481, 522 | 402, 482, 521 | 403, 483, 520 |
| Reference I | 2 | 200 | 720, 560, 427 | 721, 561, 426 | 722, 562, 425 | 723, 563, 424 |
| B | 1 | 160 | 560, 520, 475 | 561, 521, 474 | 562, 522, 473 | 563, 523, 472 |

1. Expect 3840×2160 luma and two 1920×1080 chroma planes. Every panel is
   960 luma or 480 chroma samples wide. Each component varies only in the
   bottom two bits across the panels. Dropping those bits collapses four
   distinct values into one.
2. Expect **display order** 0, 1, 2 with PTS 120, 160, 200 ms. The B
   picture uses both references with zero motion. Its samples are the exact
   means of corresponding reference samples. For example, the first luma
   sample is (400 + 720) / 2 = 560. Keep the PTS attached to each picture
   through reordering. The fixture supplies it in nanoseconds.
3. Remove the last byte of the final B slice. Expect a decode failure
   before accepting its output. The same cut on the standalone IDR must
   also fail.

## Construction and scope

The syntax follows [ITU-T H.265 V11 (01/2026)](https://www.itu.int/rec/T-REC-H.265-202601-I).
Sections 7.3.2, 7.3.6 and 7.3.8 describe the headers and coding units.
The 120×68 grid of 32×32 coding tree units covers 3840×2176 pixels. The
conformance window removes 16 bottom rows. Each I slice carries the first
row of units as ten-bit PCM. Vertical intra prediction copies the samples
downwards with zero residual (§8.4). Deblocking and sample adaptive offset
are disabled. B-slice skip blocks use one merge candidate and default
bidirectional prediction (§§8.5.3.2.5 and 8.5.3.3.4.2). The
[CABAC writer](../../crates/gms-media/tests/hevc_vectors/cabac.rs)
works backwards from the terminating interval using §9.3.4.3 and the
probability states in Tables 9-52 and 9-53.

The SPS signals limited range, BT.2020 primaries, PQ and BT.2020
non-constant luminance (9, 16, 9). Both chroma location fields are 1.
For 4:2:0 this centers chroma at (0.5, 0.5) in luma sample units
(§E.3.1, Table E.6), matching the [GMS scaler](scale.md). The same
section recommends type 2 for BT.2020-2 or BT.2100-2 presentation.
These vectors exercise the centered layout and color labels only.

The [rust_h265 0.5.0 decoder API](https://docs.rs/rust_h265/0.5.0/rust_h265/decoder/struct.Decoder.html)
provides the black-box check. Collect pictures during decoding and on
flush. Its [frame type](https://docs.rs/rust_h265/0.5.0/rust_h265/decoder/struct.Frame.html)
provides cropped samples and POC. Timing and color require separate
handling. The decoder can conceal missing slices, so the truncation cases
above establish rejection of these specific damaged inputs only.

## Combined path

The GMS [decoder](../../crates/gms-media/src/video/hevc.rs) accepts
one closed group of up to eight pictures at 3840×2160 or 1920×1080.
The caller supplies the picture count and expected byte lengths after
framing. A decoder might otherwise conceal a short read. A sample with
fewer or more bytes than declared fails even when the picture itself
is intact. Each Annex B sample is at most
4 MiB with one slice. The first carries VPS, SPS, PPS and IDR. Later
samples are trailing pictures. The accepted SPS subset uses one
temporal layer with no SPS reference picture lists or custom scaling
lists. The decoder uses one thread. In decoding order, associate the
cropped planes with each sample's presentation time. Require contiguous
POCs starting at zero and increasing presentation times after reordering.
Each sample requires a timestamp. Reject conflicting order, unknown
transfer or missing pictures.

Pass these three pictures through [scaling](scale.md), [tone mapping](hdr.md)
and [AVC encoding](avc.md) at 25 fps with an 8 Mbit/s budget. For the
independently decoded output use the following 8-bit Y′, Cb, Cr targets.
They were calculated from the source values via D65 and XYZ as in the
color reference, before running the combined case.

| PTS (ms) | Panel 1 | Panel 2 | Panel 3 | Panel 4 |
| ---: | --- | --- | --- | --- |
| 120 | 114,108,138 | 114,109,137 | 115,109,136 | 116,110,136 |
| 160 | 178,138,76 | 176,139,72 | 175,141,67 | 173,142,61 |
| 200 | 184,154,19 | 184,154,19 | 184,154,19 | 184,154,19 |

Allow four code values per component after lossy compression. Compare
the upper median of each panel's central 32×32 luma and 16×16 chroma
areas. All three timestamps must match exactly. Run
`cargo test --locked -p gms-media --test hevc -- --nocapture`.
All twelve medians matched exactly on macOS arm64 with Rust 1.101.0.
This batch interface is independent of the worker and container parser.
The decoder crate is MIT OR Apache-2.0 with no active runtime dependencies.

## Matching 1080p input

`reordered_hd()` encodes the same panels, POCs, PTSs and color information
directly on a 60×34 grid of 32×32 coding tree units. The conformance
window removes eight bottom rows from 1920×1088, leaving 1920×1080 luma
and 960×540 chroma. Each panel spans 480 luma and 240 chroma samples.
This provides an independent input for comparing the 1080p path with
the half-size result of the 2160p path.

For each raster seek one tick before or after 160 ms, restarting from
the group's IDR. The first picture at or after the target must match
the entire B picture at 160 ms or the reference at 200 ms respectively.
No picture follows the last timestamp. A damaged HD group must not
affect a subsequent complete one.
