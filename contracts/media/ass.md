<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Positioned ASS reference

The [synthetic 64×48 script](../../crates/gms-media/src/subtitle/ass/example.rs)
uses the [ASS v4+ format](https://github.com/libass/libass/wiki/ASS-File-Format-Guide)
and [Aegisub position and alignment rules](https://aegisub.org/docs/latest/ass_tags/#set-position).
The GMS Mono 8 test face uses the Basic Latin bitmap API in
[font8x8 0.3.1](https://docs.rs/font8x8/0.3.1/font8x8/). Each glyph has
an 8×8 cell. The leftmost dot is bit zero. An integer scale repeats each
dot in both directions. Alignment 7 anchors the cell at its top left.

## Expected pictures

Start with limited-range black (16, 128, 128). Use 100 ns ticks. A
centisecond is 100,000 ticks. Include each start and exclude each end.
Coordinates are zero-based, with both bounds of each ink box included.

| Glyph | Active seconds | Cell origin | Size | Ink box | Y′ Cb Cr |
| --- | --- | --- | --- | --- | --- |
| Red L | 0.25 to 1.25 | (8, 6) | 16 | (8, 6) to (21, 19) | 63 102 240 |
| Blue A | 0.50 to 1.50 | (44, 30) | 8 | (44, 30) to (49, 36) | 32 240 118 |

At 1 s the L stem includes (10, 8), leaves (8, 8) black and its foot
reaches (21, 19). The A includes (46, 30) and (46, 34), with a hole at
(46, 32). All samples outside both cells must stay unchanged.
Convert opaque ABGR primary colors using
[BT.709-6, §§3.2–3.4](https://www.itu.int/dms_pubrec/itu-r/rec/bt/R-REC-BT.709-6-201506-I%21%21PDF-E.pdf)
and round to 8-bit codes. Average the four final chroma pairs per
centered 2×2 cell, rounding ties up. At (44, 30) only one dot of the
block is blue, giving (156, 126). At (46, 30) all four are blue.
All checks use exact integers. For ABGR `&H0050185C` the exact luma
code is 52.5. Round the tie up to 53 and require chroma (146, 156).

For an odd-position check, put `A,A` at (31, 31) on chroma (100, 152).
Expect blue dots at (33, 31) and (49, 31), with three background samples
per cell giving chroma (135, 144). Overlapping lines paint in ascending
layer order, with later dialogue winning ties.

Seek directly from 1 s to 1.75 s. The first new picture must equal
the untouched source at the new timestamp. Seeking back must restore
only the text active at the requested time.

## Supported subset

Require the v4+ header and field order shown in the fixture, TV.709,
zero margins, no effects, explicit integer `\pos`,
plain printable Basic Latin and opaque, undecorated GMS Mono 8 styles
with sizes 8 through 64 in steps of eight. Each line must fit fully
inside its script raster. This raster must match the positive, even
frame dimensions up to 3840×2160. Reject unavailable fonts, unrecognized
styles, drawings, effects and unsupported overrides. No host fonts,
embedding, shaping, animation or fallback rendering are used.

Limit a script to 1 MiB, 64 styles, 4096 dialogue lines, 256 glyphs per
line and 32 simultaneously visible lines. Higher layers paint last.
Run `cargo test --locked -p gms-media --lib subtitle::ass`.

## Compressed output

The [AVC check](../../crates/gms-media/tests/burned.rs) enlarges the
canvas to 1920×1080, moves the red L to (160,160) and uses 64-pixel
cells. After seeking to 1.21 s, the independently decoded sample
at (172,172) must have luma 63. At 1.25 s the sample must return to 16.
Allow 12 levels of compression error. Run
`cargo test --locked -p gms-media --test burned`.
