<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# PGS sidecar and burn-in reference

## Scope and public basis

This is the isolated GMS profile for #74. It consumes one selected SUP byte
stream. [Matroska's HDMV mapping](https://www.matroska.org/technical/subtitles.html#hdmv-presentation-graphics-subtitles)
identifies Blu-ray Part 3 §9.14 and describes storage in Matroska blocks.
Those blocks require SUP framing before this stage. This profile does not
claim full Blu-ray compliance. The following public interface descriptions
were checked on 2027-01-01.

- [SUP framing](https://docs.rs/oxideav-sub-image/0.0.11/oxideav_sub_image/pgs/),
  [window records](https://docs.rs/oxideav-sub-image/0.0.11/oxideav_sub_image/pgs/fn.parse_wds.html)
  and [indexed runs](https://docs.rs/oxideav-sub-image/0.0.11/oxideav_sub_image/pgs/fn.decode_rle.html)
  give the 13-byte header, window count and literal, 6-bit and 14-bit runs.
- [PGS display sets](https://freemkv.org/docs/bluray/#pgs-subtitles-0x90)
  describe segment types, object references, flag bits and clear events.
  The [SUP field tables](https://blog.thescorpius.com/index.php/2017/07/15/presentation-graphic-stream-sup-files-bluray-subtitle-format/)
  give the palette byte order and object sequence flags.
- [BT.709-6 §3](https://www.itu.int/dms_pubrec/itu-r/rec/bt/R-REC-BT.709-6-201506-I%21%21PDF-E.pdf)
  supplies the narrow-range coding of the destination. GMS assumes the
  selected palette uses the same color space. SUP carries no separate
  color-management contract here.

## Accepted stream

Read big-endian `PG`, 32-bit PTS and DTS, type and 16-bit payload length.
Only composition PTS sets presentation time. Convert the 90 kHz clock to
100 ns ticks by rounding up (first tick at or after the event). Require
strictly increasing composition times without wrap. The picture lasts
until the next composition, excluding that instant. A zero-object
composition clears the picture. Require an explicit final clear.

Each visible set has a PCS (0x16), optional WDS (0x17), PDS (0x14),
one complete ODS (0x15, sequence 0xc0) and empty END (0x80). A clear has
only PCS, optional WDS and END. One window may be defined. A WDS declaring
zero windows is allowed only on a clear. Omitting the WDS entirely uses
the canvas for window zero. The ODS data length includes
both dimensions. Every row must have exactly the declared width followed
by 00 00. Every used palette index must be defined in this set. GMS
rejects cropping, multiple objects, fragmented objects, palette updates
and reuse of definitions from another set. Composition numbers, frame
rate, palette and object versions and DTS do not set timing or identity.

An even canvas up to 3840×2160 must match the source frame. No resizing
or clipping. Limit input to 64 MiB, compositions to 16,384 and decoded
index storage to 64 MiB per track. A seek selects the last composition
at or before the requested frame, independently of prior requests.
The optional forced-only filter checks object flag 0x40. Selecting an
entire track by its filename is a separate decision.

## Independent synthetic controls

Use an untouched black 1280×720 frame (Y′ 16, Cb and Cr 128), a 32×16
window at the origin and object 7. Coordinates are zero-based. Blend
each luma code with opacity A/255. For each chroma sample average the
four blended codes of its centered 2×2 luma cell, counting uncovered
pixels as transparent. Round only the final code, with ties up.

1. T1 pairs `Amber.mkv` and `Amber.fr.forced.sup` without changing the
   subtitle. The first object is forced, the second is ordinary. Only
   the first is visible under the object filter. Compatible-client byte
   delivery needs a separate server test. The shared SUP sample in
   `crates/gms-media/src/subtitle/pgs/example.rs` uses the T2 symbol on a
   synthetic 64×48 canvas between 0.5 s inclusive and 1.5 s exclusive.
2. T2 displays a 4×2 symbol at (2, 2) from 90,000 to 180,000 on the SUP
   clock. Its rows of indices are `1120` and `1102`. Index 0 is transparent.
   The PDS tuples (Y′, Cr, Cb, A) are (80, 176, 96, 255) for 1 and
   (204, 112, 160, 128) for 2. Expected luma rows are [80, 80, 110, 16]
   and [80, 80, 16, 110]. The two chroma cells are (Cb 96, Cr 176)
   and (Cb 136, Cr 124). The first and last active 100 ns ticks are
   10,000,000 and 19,999,999. Adjacent ticks are unchanged.
3. T3 first requests 3.5 s, then 1.5 s. A fresh composition from
   270,000 to 360,000 reuses object and palette IDs. At (9, 5) the
   rows are `01` and `10` with index 1 now (200, 96, 160, 255).
   Only (10, 5) and (9, 6) have Y′ 200. Each affected chroma cell has
   Cb 136 and Cr 120. Seeking back must reproduce only the T2 symbol.

Run `cargo test --locked -p gms-media --lib subtitle::pgs`.

## Encoding check

An additional 1920×1080 forced PGS display set contains one opaque 16×16
square at (0, 0) in studio white. The display starts at 3,600 and ends
at 7,200 on the 90 kHz clock. For video PTS of 0, 40 and 80 ms, the
independently decoded luma at (8, 8) must be 16, 235 and 16 within 12
levels. A point outside the symbol must remain black. All original
frames stay black. The 64×48 case is separately delivered byte for byte
over the Direct Play HTTP interface.

Run `cargo test --locked -p gms-media --test burned`. The output is a
bounded AVC batch. The live worker does not yet request this mode.
