<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# HEVC Main 10 pictures in Matroska

This video-only writer serves a short, already validated group of 1–8
independent UHD pictures. Each Annex B access unit is at most 4 MiB.
Require timestamps 0, 400000, 800000 and so on in 100 ns ticks. The caller
checks each decoded picture for 3840×2160 Main 10, progressive 4:2:0,
centered chroma and limited-range BT.2020/PQ and checks any HDR10+
metadata. The writer checks sample sizes, timing and NAL framing. It has
no entropy decoder or independent check of dynamic metadata semantics.

## Mapping and profile

The [Matroska HEVC mapping](https://www.matroska.org/technical/codec_specs.html#v_mpeghisohevc)
specifies `V_MPEGH/ISO/HEVC` with an HEVCDecoderConfigurationRecord in
`CodecPrivate`. [ISO/IEC 14496-15:2024](https://www.iso.org/standard/89118.html)
identifies the NAL storage standard. The public ISO catalogue gives the
scope only. The public [configuration record fields](https://docs.rs/scuffle-h265/0.2.2/scuffle_h265/struct.HEVCDecoderConfigurationRecord.html)
and [array definitions](https://docs.rs/scuffle-h265/0.2.2/scuffle_h265/struct.NaluArray.html)
describe rate units, length sizes and completeness. The W3C
[HEVC registration of 8 June 2026](https://www.w3.org/TR/2026/DNOTE-webcodecs-hevc-codec-registration-20260608/)
also distinguishes this out-of-band configuration from Annex B.

Use the [H.265 V11 (01/2026)](https://www.itu.int/rec/T-REC-H.265-202601-I/en)
base-layer syntax in §§7.3.1–7.3.3 and Annex B. Require VPS, SPS and PPS
in order, one optional prefix SEI and one IDR (type 19 or 20). Both
three- and four-byte start codes are accepted. The shared splitter takes
at most eight NAL units per access unit and keeps their two-byte headers.
The writer accepts only the four- or five-unit order above.
Require matching general
profile, tier, compatibility, constraint and level bits in the VPS and SPS
after removal of emulation prevention bytes. Copy these twelve bytes
into the version 1 record. Use [rust_h265 0.5.0](https://docs.rs/rust_h265/0.5.0/rust_h265/nal/fn.parse_nal.html)
to access the raw byte sequence payload of each parameter set for this
comparison. The [synthetic test pictures](hevc-vectors.md)
use Main 10 High tier, profile compatibility bit 2 and level 5.1.
The profile byte is 0x22 and the level byte is 153. A second framing
test supplies Main tier at level 5.0, expecting 0x02 and 150.

Signal unspecified spatial segmentation and parallelism, chroma format
1 and both depth offsets 2. At 25 fps the average frame rate field is
6400 (25 × 256). Constant frame rate 1, one nested temporal layer and
length size minus one 3 combine into 0x4f. Write three complete arrays,
each with a single 16-bit-length-prefixed NAL unit including its header.
Each parameter set must fit 65535 bytes and match every later copy.
The optional SEI and IDR use four-byte lengths inside the SimpleBlock.
All stored NAL bytes retain the original emulation prevention bytes.

## Timing and checks

[RFC 8794 §6](https://www.rfc-editor.org/rfc/rfc8794.html#section-6)
permits fixed-width size fields. [RFC 9559 §§5–6, 10–11 and 22](https://www.rfc-editor.org/rfc/rfc9559.html)
defines track metadata, placement, block flags, timestamps and indexing.
Use one enabled video track (1), a 1 ms timestamp scale, a 40000000 ns
default duration and one cluster per IDR. Each block has relative time 0,
the keyframe flag and no lacing. Provide one cue per cluster. Set 10-bit
depth, both chroma siting fields to 2, range 1, primaries 9, transfer 16
and matrix 9. Do not invent mastering or content-light data.

The [unit tests](../../crates/gms-media/src/mkv/hevc/tests.rs) use short
structural NALs to isolate framing. Compare the record prefix and raw
arrays to independent byte expectations, including escaped zero runs.
Check the metadata-bearing and plain sample payloads, cluster times
and cue offsets. A changed parameter set, second SEI, partial slice,
missing bytes, incorrect timestamps or excessive sizes must fail.
Run `cargo test --locked -p gms-media --lib mkv::hevc`.
