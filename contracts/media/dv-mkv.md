<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Single-picture Dolby Vision input in Matroska

[`mkv::vision::read`](../../crates/gms-media/src/mkv/vision.rs) extracts
the track configuration and one Annex B access unit for the
[synthetic 8.1 input](../../crates/gms-media/tests/hevc/dv_input.rs).
The caller still has to verify the profile, compatibility flags, RPU,
static SEI and decoded picture before selecting a playback target. See
[the independent metadata values](dv81.md).

## Container

[RFC 8794 §§4–7](https://www.rfc-editor.org/rfc/rfc8794.html#section-4)
defines EBML framing. [RFC 9559 §§5–6, 10–11 and 22](https://www.rfc-editor.org/rfc/rfc9559.html)
defines the Matroska elements, SimpleBlock, timestamps and indexing.
The following restrictions describe the test profile. Other valid
Matroska layouts can be rejected.

* Read a known-size EBML v1 / Matroska v4 document of at most 4 MiB,
  with a budget of 64 elements. Require a single segment containing
  Info, Tracks, Cluster and Cues in that order. Reject extra fields,
  content transformations, additional tracks and trailing data.
* Require video track 1, `V_MPEGH/ISO/HEVC`, no lacing, a 1 ms timestamp
  scale, 40 ticks of duration and a 40000000 ns default duration.
  The only SimpleBlock starts with `81 00 00 80`. Both cluster and
  relative timestamps are zero. The only cue names track 1 at time
  zero and must point to the cluster relative to the segment data.
* Require progressive 3840×2160 video, ten bits per channel, matrix
  9, transfer 16, primaries 9, range 1 and both chroma siting values 2.
  Require 1 ≤ MaxFALL ≤ MaxCLL ≤ 1000 cd/m². Return both values to
  the caller for comparison with the SEI and RPU. The gray test input
  declares 100 cd/m² for each. The mastering coordinates
  in red, green, blue and white order are (0.708, 0.292), (0.170, 0.797),
  (0.131, 0.046) and (0.3127, 0.329). Maximum and minimum luminance
  are 1000 and 0.0001 cd/m². Duration and mastering values use the
  exact binary64 representations in this profile.

## Track and sample framing

[RFC 9559 §5.1.4.1.17](https://www.rfc-editor.org/rfc/rfc9559.html#section-5.1.4.1.17)
defines BlockAdditionMapping (`0x41e4`). The
[Matroska dvvC mapping](https://www.matroska.org/technical/block_additional_mappings.html#dvvc)
and [IETF codec draft 22 §6.2.8](https://datatracker.ietf.org/doc/html/draft-ietf-cellar-codec-22#section-6.2.8)
assign `0x64767643` to the Dolby Vision configuration type. Check this
value in `0x41e7` and return all 24 bytes from `0x41ed` unchanged. The
record applies to the track. The RPU travels in the coded sample.

Use [the HEVC mapping in draft 22 §3.3.9](https://datatracker.ietf.org/doc/html/draft-ietf-cellar-codec-22#section-3.3.9)
and the [GMS Main 10 configuration record](hevc-mkv.md). Extract the
three length-prefixed arrays in VPS, SPS, PPS order. Rebuild the entire
record from those units and require byte equality with CodecPrivate,
including the array counts and four-byte length mode.

[H.265 V11 (01/2026) §7.4.2 and Annex B](https://www.itu.int/rec/T-REC-H.265-202601-I/en)
define the NAL headers, escape rules and byte-stream format. Accept
exactly three four-byte-length-prefixed NALs in the block, of types
39 (prefix SEI), 20 (IDR_N_LP) and 62 (RPU in this profile). Require
base layer, temporal ID zero and a first slice. Prepend the three
parameter sets. Use four-byte start codes throughout and preserve
the original NAL bytes including emulation prevention.

## Controls

Run `cargo test --locked -p gms-media --lib mkv::vision`. The
[structural vectors](../../crates/gms-media/src/mkv/vision/tests.rs)
use short NALs to isolate framing from decoding. Check the exact
configuration and all six NALs. Mutate the colour, mapping, clock,
cue, parameter arrays, escapes and block lengths independently. Reject
every truncated prefix of the document and any trailing byte.
