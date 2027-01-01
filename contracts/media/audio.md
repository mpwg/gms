<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# PCM reference cases

## Channel mapping

The reference stereo mix follows the 3/2 to 2/0 matrix in
[ITU-R BS.775-4, Annex 4, Table 2](https://www.itu.int/dms_pubrec/itu-r/rec/bs/R-REC-BS.775-4-202212-I%21%21PDF-E.pdf#page=10).
Labels identify speaker positions regardless of input order. For this
5.1 profile the low-frequency effects channel is omitted. No bass
management, normalization, clipping or dynamic compression is applied.
An encoder must allow for headroom or apply a declared gain separately.

Each input channel contains one isolated pulse of amplitude 0.25 in a
separate frame. All other samples are zero. The absolute tolerance on
each output sample is 0.000001. The matrix uses the table's four-decimal
gains.

| Input | Left | Right |
| --- | ---: | ---: |
| Left | 0.25 | 0 |
| Right | 0 | 0.25 |
| Center | 0.176775 | 0.176775 |
| LFE | 0 | 0 |
| Left surround | 0.176775 | 0 |
| Right surround | 0 | 0.176775 |

Test one additional input with the channels permuted and both front
channels active. Stereo input passes through in left, right order.
Missing, repeated or unknown positions, truncated frames and nonfinite
values must fail before producing output.

## Sample rate conversion

The [offline resampler](../../crates/gms-media/src/audio/resample.rs)
converts up to 60 seconds of stereo PCM from 48 kHz to 44.1 kHz. A
centered [windowed sinc](https://dspguide.com/ch16/1.htm) uses a 21 kHz
cutoff and 147 fractional delays. Each output time is derived from its
absolute sample index. The output count rounds to the nearest frame,
with ties rounded up. This mode needs later samples and is unsuitable
for concatenating independently converted chunks.

For one second of input, require exactly 44,100 output frames. Isolated
left and right impulses at 0.25 and 0.75 seconds must peak at frames
11,025 and 33,075 respectively. At 1 and 20 kHz the maximum absolute
error away from the endpoints must stay below 0.001. At 22.1 and 23 kHz
the corresponding peak must stay below 0.001. Edge tests use constant
input and check unity gain. The identity paths for 32, 44.1 and 48 kHz
must preserve signed zero.

Run `cargo test --locked -p gms-media audio::`. These checks start with
PCM and make no claim about decoding a particular input codec.

## AAC-LC encoding

Run `cargo test --locked -p gms-media --test aac -- --nocapture`.
The [encoder](../../crates/gms-media/src/audio/aac.rs) accepts one
negotiated stereo target, either 48 or 44.1 kHz AAC-LC at a requested
192 kbit/s. It returns raw access units with an AudioSpecificConfig,
leading priming and trailing padding in frames per channel. A caller
must preserve both trim counts when packaging the stream. PCM must be
finite, within ±1 and at most 60 seconds long. Unsupported HE-AAC and
32 kHz requests fail before encoding. The worker does not yet request
audio conversion.

[ruaac 0.2.0](https://docs.rs/ruaac/0.2.0/ruaac/struct.AacEncoder.html)
uses its Rust encoder with only the `std` feature and no additional
runtime crates. Its [MIT distribution](https://docs.rs/crate/ruaac/0.2.0)
attributes its codebook and band values to ISO/IEC 14496-3 and 14496-5.
Include the upstream notice and review codec licensing before release.
[Symphonia 0.6.1](https://docs.rs/symphonia-codec-aac/0.6.1/symphonia_codec_aac/struct.AacDecoder.html)
is an independent Rust decoder used only in tests.

Decode each 1,024-frame packet using only the two configuration bytes.
Verify the decoded channel count and sample rate. Trim 1,024 leading
frames and the indicated tail. Each 0.8 input impulse must produce its
channel's absolute peak above 0.10 within two frames of the input.
All positions below are zero-based, measured after trimming.

| Rate | Frames | Config | Packets | Tail | Channel | Input | Decoded |
| ---: | ---: | --- | ---: | ---: | --- | ---: | ---: |
| 48,000 | 8,192 | 11 90 | 9 | 0 | Left | 2,048 | 2,048 |
| 48,000 | 8,192 | 11 90 | 9 | 0 | Right | 5,013 | 5,013 |
| 44,100 | 5,003 | 12 10 | 6 | 117 | Right | 4,991 | 4,991 |

These measurements cover packet timing and channel identity. Perceptual
quality, playback on a device and repeated seeks need separate checks.
