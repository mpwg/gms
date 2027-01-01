<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# AVC reference sequence

The [integration test](../../crates/gms-media/tests/avc.rs) checks one
progressive, square-pixel, 8-bit 4:2:0 target. It uses
[ITU-T H.264 (06/2026)](https://www.itu.int/rec/T-REC-H.264-202606-I/en),
§7.3.2.1.1 and Annexes A, B and E for parameter sets, profile constraints,
byte-stream framing and video usability information. The independent
[rust_h264 0.6.1 decoder](https://docs.rs/crate/rust_h264/0.6.1)
receives each Annex B packet with its presentation timestamp. Flush
the decoder and check all four pictures in display order.

## Encoder boundary

The [batch encoder](../../crates/gms-media/src/video/avc.rs) uses
`h264r-common` and `h264r-encoder` 0.2.1 (Apache-2.0) with default
features disabled on both. Its [encoder configuration](https://docs.rs/h264r-encoder/0.2.1/h264r_encoder/config/struct.EncoderConfig.html)
uses the FastScreen preset, one thread, a GOP length of 25, one
reference picture and no B pictures. Each batch contains 1–50
contiguous 1080p25 SDR pictures, at most two seconds. Average bitrate
control accepts targets from 1,000 through 8,000,000 bits/s in
1,000-bit/s increments. The test decoder is a dev dependency only.

## Pictures and timing

Require the [Constrained Baseline signalling in RFC 6184, Table 5](https://www.rfc-editor.org/rfc/rfc6184.html#section-8.1)
for profile 66 with constraint set 1,
1920×1080 visible pixels and fixed 25 fps. For progressive pictures,
the signalled time scale must equal 50 times the nonzero tick duration
in clock units. Require limited range and BT.709 primaries, transfer and
matrix (1, 1, 1). Both chroma sample locations must be centered (type 1).
The first packet must carry SPS and PPS.

Generate four panels with Y′, Cb and Cr initially 128. Three 16×16
squares at x = 64, 96 and 128, y = 64, show the frame number in binary,
most significant bit first. Use Y′ = 32 for zero and 224 for one.
A second 16×16 mark at y = 528 has Y′ = 235 and moves horizontally.

| Number | Bits | Marker x | PTS in 100 ns ticks |
| ---: | :---: | ---: | ---: |
| 1 | 001 | 240 | 0 |
| 2 | 010 | 720 | 400000 |
| 3 | 011 | 1200 | 800000 |
| 4 | 100 | 1680 | 1200000 |

At each square's center (+8, +8), allow an absolute error of at most
12 luma levels and 2 chroma levels. Check every possible marker position
in every picture. Unoccupied positions must show the neutral background
again. Timestamps, picture count and order must match exactly.

## Rate and profile refusal

Include every packet byte, including start codes and parameter sets,
over the four frame intervals (4/25 seconds). At 8,000,000 bits/s this
allows at most 160,000 bytes in total, with no tolerance. This measures
the elementary stream average for this sequence only. It excludes
container overhead and does not establish a peak rate or buffer model.

The reference run on aarch64-apple-darwin with Rust 1.101.0 produced
8,532 bytes in 160 ms of presentation time, or 426,600 bits/s. The rate
test measures the same packets that the independent decoder reads.
This observed size applies to the low-motion panels above. The acceptance
criterion is the byte ceiling. No real-time throughput, production
streaming or quality on other material has been established.

The encoder rejects any batch over budget with
`io::ErrorKind::InvalidData`. The one-picture unit test requests
1,000 bits/s, allowing only five bytes at 25 fps. Even the parameter
sets exceed that budget.

Changing the requested profile to High 10 must fail with
`io::ErrorKind::Unsupported`. No alternative profile is acceptable.

Run `cargo test --locked -p gms-media --test avc -- --nocapture` for the
measurement and `cargo test --locked -p gms-media --lib video::avc` for
input validation and refusal checks.
