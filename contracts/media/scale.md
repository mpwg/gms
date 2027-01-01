<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Half-size 10-bit frames

[ITU-R BT.2100-3 (02/2025), Tables 1 and 9](https://www.itu.int/dms_pubrec/itu-r/rec/bt/R-REC-BT.2100-3-202502-I%21%21PDF-E.pdf)
supplies the square-pixel rasters and the narrow-range reference values
for black (64), white (940) and neutral chroma (512). GMS uses planar
4:2:0 with chroma centered in each 2×2 luma cell. Its reference filter
averages each non-overlapping 2×2 block of code values on each plane
separately, rounding to nearest with ties up. It preserves the color tag
and timestamps. It does no transfer conversion, range adjustment or cropping.

The [Rust tests](../../crates/gms-media/src/video/scale.rs) use synthetic
frames with these expectations.

1. A 3840×2160 black raster with a centered white disc of radius 600
   pixels becomes 1920×1080. At luma threshold 502 the central row and
   column must each span 600 white pixels within one pixel and differ by
   at most one. Each 4×4 corner patch becomes 2×2 luma samples with one
   matching chroma pair. In reading order the (Y, Cb, Cr) values are
   (129, 65, 901), (321, 277, 733), (577, 733, 277) and (837, 901, 65).
   Adjacent cells remain neutral.
2. Three 4×4 frames have marks at top left, top right and bottom right.
   At 2×2 these must remain paired with their original presentation times
   of −100, 333567 and 1000003 ticks of 100 ns, in that order.
3. Reject zero width, mismatched sizes, odd output dimensions, malformed
   planes or samples outside 0–1023 before allocating an output frame.

A separate arithmetic check uses block means 64.25, 101.5, 700.75 and
1023 for luma, 408.5 for Cb and 701.25 for Cr. Expect 64, 102, 701, 1023,
409 and 701 respectively. The off-nominal 1023 checks storage precision.

Run `cargo test --locked -p gms-media --lib video::scale`.
