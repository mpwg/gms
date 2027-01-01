<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# HDR10+ statistics in one prefix SEI

The [parser](../../crates/gms-media/src/video/hdr10plus.rs) accepts a
restricted Profile A case of Application 4, version 1. It extracts
statistics only. It does not interpret display capabilities or apply
tone mapping.

## Carriage

- [ITU-T H.265 (01/2026)](https://www.itu.int/rec/T-REC-H.265-202601-I/en)
  §§7.3.1, 7.4.2 and Annex D define the HEVC NAL and SEI framing.
  [ATSC A/341:2026-04](https://www.atsc.org/wp-content/uploads/2026/04/A341-2026-04-Video-HEVC.pdf#page=22)
  §6.3.2.2.2 identifies the registered T.35 message in a prefix SEI.
- For the registration codes and field widths see
  [ATSC S34-582r4, Annex A.2, Tables 1–2](https://www.atsc.org/wp-content/uploads/2018/02/A341S34-1-582r4-A341-Amendment-2094-40.pdf#page=5).
  This historical draft predates version 1. The statistical constraints
  here follow [SMPTE ST 2094-40:2020](https://pub.smpte.org/doc/st2094-40/20200409-pub/st2094-40-2020.pdf)
  §§8.3–8.7 and 9.4.

Pass one escaped NAL without a length or start code. GMS requires
layer 0 and temporal ID 0 (header `4E 01`), SEI type 4, a 49-byte
payload beginning `B5 00 3C 00 01 04 01`, then one RBSP trailer byte
`80`. Count payload bytes after removing mandatory emulation prevention.
Reject missing, dangling or unnecessary escapes and any other payload.

## Reference values

Use one full-picture window. For this statistics-only case the target
field, both peak-luminance flags, bright fraction, tone mapping and
saturation flags are zero. Under §8.6 a zero bright fraction means
that the measurement is unavailable. GMS accepts just this case and
the recommended set of indices below. The final five payload padding
bits are zero.
GMS retains the 17-bit RGB maxima, average and distribution values as
integers in units of 0.00001. The allowed range is 0 through 100000.

Use a uniform synthetic scene with raw RGB (10000, 5000, 2000).
Its average maximum is 10000. With the nine indices 1, 5, 10, 25, 50,
75, 90, 95 and 99, the distribution values are
10000, 0, 255, 10000, 10000, 10000, 10000, 10000 and 10000.
Zero-based positions 1 and 2 have fixed values under §8.5.4. Exclude
both from the monotonicity and peak checks. Index 99 represents the
99.98th percentile. The all-zero MaxSCL tuple signals an unavailable
measurement, so it supplies no upper bound beyond the allowed range.

Increasing the uniform red value to 100000 also raises the mean and
all measured percentiles to 100000. The escaped NAL then contains
`00 00 03 03`. Only the first `03` in this sequence is an escape.

Run `cargo test --locked -p gms-media --lib video::hdr10plus`. These
isolated checks establish neither whole-stream signalling nor certification
against a display profile.
