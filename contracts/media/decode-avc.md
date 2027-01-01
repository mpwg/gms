<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Closed AVC groups for seek tests

The [coded-input test](../../crates/gms-media/tests/decode_avc.rs) covers
two subsets of [ITU-T H.264 (06/2026)](https://www.itu.int/rec/T-REC-H.264-202606-I/en).
Use §§7.3.2–7.3.4 for parameter sets, slice headers and alignment, Annex B
for byte-stream framing, Annex E for colour and chroma position and
[RFC 6184 Table 5](https://www.rfc-editor.org/rfc/rfc6184.html#section-8.1)
for the Constrained Baseline indication. Profile 66 requires constraint
set 1 for this subset.

## Supported input

Each group contains 1–8 complete samples of at most 4 MiB each. It starts
with an SPS, PPS and IDR slice, in that order. The SPS and PPS each have
an RBSP limit of 1024 bytes. Each following sample has one P slice. The
profile accepts no other NAL units. Require one short-term reference,
contiguous frame numbers from zero, POC type 0 with counts
0, 2, 4 and so on, and no list modifications or weighted prediction.
Require explicit square pixels, BT.709 colour tags (1, 1, 1), limited
range and both chroma location fields set to 1. Both profiles are
progressive 8-bit 4:2:0. For 1080p crop eight lines from 1920×1088.

| Profile | Display sizes | Entropy and transforms |
|---|---|---|
| Constrained Baseline | 1280×720 and 1920×1080 | CAVLC, 4×4 |
| High (100, no constraint flags) | 1920×1080 and 3840×2160 | CABAC, 8×8 enabled, no custom scaling lists |

For High P slices check the CABAC initialization index before reading
the quantizer delta. Require one bits up to the byte boundary and enough
data for the nine-bit initial arithmetic offset in both slice types.

Use the [h264r-common 0.2.1 VUI fields](https://docs.rs/h264r-common/0.2.1/h264r_common/params/vui/struct.Vui.html)
to check both chroma locations. The [rust_h264 0.6.1 decoder](https://docs.rs/rust_h264/0.6.1/rust_h264/decoder/struct.Decoder.html)
releases the previous picture at a new picture boundary. Flush once
for the last one. Preserve increasing container timestamps in 100 ns
ticks independently of the signalled frame rate. Use a
fresh decoder for each group, including when seeking backward or after
a failed group. The caller supplies the expected picture count separately
and replays from the IDR before selecting the first picture at or after
the requested timestamp. Discard the whole output on failure.

## Detectable damage and limits

The caller supplies each expected size independently, in bytes of the
same Annex B representation. Account for start codes and parameter sets
when adapting container lengths. The decoder compares the actual bytes
to that size before feeding any samples. A missing picture or a shorter
sample fails with `UnexpectedEof`. Keep the original
[decoder error](https://docs.rs/rust_h264/0.6.1/rust_h264/error/enum.DecodeError.html)
when the codec reports a syntax problem.

Sample counts and lengths alone cannot establish integrity. In a separate
experiment, rust_h264 0.6.1 returned all three pictures with counts 0, 2
and 4 after the first 720p sample was shortened from 3664 to 1832 bytes.
No decoder error was reported. The external size check catches this
truncation when the original size is known. In the 1080p test, removing
the final byte of the last P picture and reducing its declared size as
well still produces an `InvalidSyntax` decoder error. Damage of equal
length or with a matching incorrect size can remain undetected. GMS
validates the slice headers and relies on the codec for the slice data.

## Independent input and expectations

Generate three constant I420 panels directly with the
[h264r-encoder 0.2.1 public API](https://docs.rs/h264r-encoder/0.2.1/h264r_encoder/config/struct.EncoderConfig.html)
without going through the GMS encoder. Use 25 fps, one reference picture,
one thread, no B pictures, constrained baseline and quantizer 12.
Repeat at 1920×1080 and 1280×720. Encode the same sequence in High at
1920×1080 and 3840×2160. Check the actual SPS profile and PPS flags
before seeking one 100 ns tick to either side of the 160 ms marker.
The display times and colour triplets
match the first panel of the existing [HEVC exercise](../../crates/gms-media/tests/hevc.rs).
Use BT.709 narrow-range, progressive 8-bit 4:2:0 and chroma centered in
both directions. Require exact timestamps and dimensions. Allow four
code levels of error per component at each sample point because AVC
quantization is lossy.

| Time in ms | PTS | Y′ | Cb | Cr |
|---:|---:|---:|---:|---:|
|120|1200000|114|108|138|
|160|1600000|178|138|76|
|200|2000000|184|154|19|

Seeking to 161 ms must yield 200 ms. Replaying from the same IDR for
159 ms or exactly 160 ms must yield 160 ms. A subsequent damaged group
must neither produce a partial result nor alter the next valid group.

Run `cargo test --locked -p gms-media --test decode_avc`.
