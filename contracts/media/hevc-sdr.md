<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# HEVC SDR elementary streams

The [coded-input tests](../../crates/gms-media/tests/hevc/sdr.rs) exercise
the video profiles of `hevc8`, `hevc8-mp4` and `hevc10` in
[required.json](required.json). They operate on Annex B pictures in
memory. They do not establish MP4 or Matroska demux, audio decoding,
subtitle handling or end-to-end playback of those combinations.

## Input and reference

Use the [original picture generator](../../crates/gms-media/tests/hevc_vectors/mod.rs)
and the [closed-group construction](hevc-vectors.md). The reference
syntax comes from [H.265 V11 (01/2026)](https://www.itu.int/rec/T-REC-H.265-202601-I/en),
§§7.3.2–7.3.3, 7.3.8, 8.3–8.5, 9.3 and Annexes A and E. Use
[H.273 (07/2024)](https://www.itu.int/rec/T-REC-H.273/en) and
[BT.709-6](https://www.itu.int/rec/R-REC-BT.709-6-201506-I/en) for SDR
colour signalling. Require progressive 4:2:0, narrow range, primaries,
transfer and matrix each 1, and both chroma location fields 1. This
last condition puts chroma at the centre of each 2×2 luma cell.

Encode Main (profile 1) at 1920×1080 and 3840×2160 with native 8-bit
PCM and both SPS depth offsets 0. Encode Main 10 (profile 2) at
3840×2160 with native 10-bit PCM and both offsets 2. Reject a Main 10
SDR control at 1920×1080, outside the selected profile. One column of
the table gives the leftmost vertical panel as (Y′, Cb, Cr).
In panel k from 0 to 3, add k to Y′ and Cb and subtract k from Cr.
The low two bits of all three 10-bit components therefore vary across
the four panels, even though truncation to eight bits would collapse
each group to one value.

| Time | Picture | Main | Main 10 |
|---:|---|---|---|
| 120 ms | IDR | (64, 96, 159) | (400, 480, 523) |
| 160 ms | bidirectional | (128, 128, 127) | (560, 520, 475) |
| 200 ms | future reference | (192, 160, 95) | (720, 560, 427) |

Supply the reference pictures first, then the bidirectional one. All
components of the middle picture are exact averages. Require all samples
of each reconstructed plane to match, including an isolated IDR in
each bit depth. Reject missing or truncated samples
and verify a fresh clip after failure. The [rust_h265 0.5.0 frame API](https://docs.rs/rust_h265/0.5.0/rust_h265/decoder/struct.Frame.html)
supplies the cropped planes as [native U8 or U16 data](https://docs.rs/rust_h265/0.5.0/rust_h265/enum.PixelData.html).

## Entry points and seeking

`hevc::decode_sdr` and `hevc::seek_sdr` return 8-bit BT.709 frames.
`decode_sdr10` and `seek_sdr10` preserve ten bits and the BT.709 tag.
The existing `decode` and `seek` remain specific to HDR10. The SDR
functions do no tone mapping or bit-depth conversion. Each call starts
at the IDR and keeps the original container timestamps. The first
frame at or after 1599999 ticks is the 160 ms picture, at 1600001 ticks
it is the 200 ms picture. One tick is 100 ns.

Run `cargo test --locked -p gms-media --test hevc` for the SDR controls,
existing HDR10 tests and HDR10+ regression coverage.
