<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# HDR10 to SDR reference

This isolated transform takes square-pixel, centered planar 4:2:0
BT.2020 non-constant luminance with PQ transfer and narrow 10-bit range.
The output uses the same dimensions, chroma placement and presentation
time, with BT.709 primaries, transfer and matrix in narrow 8-bit range.
The output type has no HDR fields. Reject unknown transfer functions.

## Reference calculation

1. Subtract (64, 512, 512) and divide by (876, 896, 896). Invert
   [BT.2020-2](https://www.itu.int/dms_pubrec/itu-r/rec/bt/R-REC-BT.2020-2-201510-I%21%21PDF-E.pdf)
   non-constant luminance using the shared chroma of each 2×2 cell.
2. Clamp R′, G′ and B′ to [0, 1] before the PQ electro-optical transfer
   in [BT.2100-3, Table 4](https://www.itu.int/dms_pubrec/itu-r/rec/bt/R-REC-BT.2100-3-202502-I%21%21PDF-E.pdf).
   Convert the resulting linear RGB in cd/m² to XYZ and then linear
   BT.709 RGB using the two sets of xy primaries and the common D65
   white point.
3. Apply the GMS reference curve independently to each component. For
   nonnegative luminance x in cd/m² use x / (100 + x). Map negative
   values to zero. This deterministic choice can change saturation.
   It does not interpret dynamic metadata or optimize for a display.
4. Use [BT.709-6, §§1.2–1.4 and 3.2–3.4](https://www.itu.int/dms_pubrec/itu-r/rec/bt/R-REC-BT.709-6-201506-I%21%21PDF-E.pdf)
   with the OETF breakpoint at 0.018. Scale luma by 219 and add 16.
   Average each 2×2 cell's chroma differences before scaling by 224 and
   adding 128. Round to the nearest integer only at the end.

## Expected fields

A separate double-precision calculation solved each primary matrix
against D65 before mapping the following uniform fields. Allow at most
one code value of error per component. Neutral chroma must stay exactly
128. The second color field exercises out-of-gamut linear red at
approximately −14.44 cd/m².

| Input Y′ Cb Cr | Output Y′ Cb Cr |
| --- | --- |
| 64 512 512 | 16 128 128 |
| 119 512 512 | 17 128 128 |
| 195 512 512 | 26 128 128 |
| 327 512 512 | 76 128 128 |
| 509 512 512 | 170 128 128 |
| 723 512 512 | 225 128 128 |
| 940 512 512 | 234 128 128 |
| 450 460 600 | 99 115 199 |
| 450 460 460 | 126 97 57 |
| 450 600 500 | 133 170 105 |
| 550 480 545 | 183 114 145 |

Run `cargo test --locked -p gms-media --lib video::hdr`. This checks
the color stage only. Bitstream tags, decoder output, display behavior
and real-time throughput need independent verification.
