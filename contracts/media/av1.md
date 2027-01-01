<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# AV1 Main keyframe reference

The [decoder](../../crates/gms-media/src/video/av1.rs) accepts one
low-overhead temporal unit carrying an independent visible keyframe.
The [AV1 specification, v1.0.0 with Errata 1](https://aomediacodec.github.io/av1-spec/)
defines OBU framing (§5.3), sequence headers (§5.5), temporal delimiters (§5.6), frame
headers (§5.9), frame OBUs (§5.10) and color signalling (§6.4).

## Input boundary

Allow at most 4 MiB. Accept an optional empty temporal delimiter followed
by exactly one sequence header and one frame OBU. Require minimal LEB128
sizes and reject extensions, missing bytes and extra OBUs. This subset
uses a single operating point without timing, display delay, frame IDs, still-picture
mode, screen content tools, super-resolution or film grain. Require an
even raster up to 3840×2160, no frame or render size override and one
uniform tile. Require Main 8-bit 4:2:0, limited BT.709 (1/1/1).
Retain the signalled chroma sample position. Value zero means unknown.

The packet and geometry checks run before pixel decoding. Each call
uses a fresh [filmcraft-av1 0.9.0 decoder](https://docs.rs/filmcraft-av1/0.9.0/filmcraft_av1/struct.Decoder.html)
with default features disabled. The [crate](https://crates.io/crates/filmcraft-av1/0.9.0)
reports an implementation derived from the AV1 specification, licensed
MIT or Apache-2.0. Its API has no hard memory quota. These limits bound
the requested picture and number of outputs. This test covers controlled
inputs only. It does not certify malformed entropy data, inter prediction,
HDR, real-time throughput or the safety of decoding untrusted media.

## Expected pictures

The [test](../../crates/gms-media/tests/av1.rs) reads the three stored
temporal units at 0, 400000 and 800000 ticks of 100 ns. At x = 1920
and y = 1088 the panels change on superblock boundaries. Apply the same
split at (960, 544) on each chroma plane. All samples must match exactly.

| Picture | Upper left | Upper right | Lower left | Lower right |
| --- | --- | --- | --- | --- |
| [0](av1/0.obu) | A | B | C | D |
| [1](av1/1.obu) | B | C | D | A |
| [2](av1/2.obu) | C | D | A | B |

The Y′, Cb, Cr triples are A (32, 96, 160), B (80, 144, 72),
C (160, 172, 212) and D (224, 128, 128). All three units have a leading
temporal delimiter, the same sequence header and the same four-byte
[configuration record](av1/header.av1c). The chroma position is unknown.
Run `cargo test --locked -p gms-media --test av1` and
`cargo test --locked -p gms-media --lib video::av1`.

On aarch64-apple-darwin with Rust 1.101.0 the three inputs were 338,
338 and 340 bytes. The unoptimized integration test checked all
37,324,800 samples in about three seconds. Generating even one 4K
picture in an unoptimized encoder took about 40 seconds in a preliminary
trial, so the regular test uses the stored packets. These observations
describe test cost only.

## Reproduce the input data

Use an empty, temporary Cargo project outside the workspace. The
[rav1e 0.8.1 encoder](https://docs.rs/rav1e/0.8.1/rav1e/struct.EncoderConfig.html)
is a reproduction tool only (BSD-2-Clause). Before writing each unit
the generator checks all visible samples of its
[independent reconstruction](https://docs.rs/rav1e/0.8.1/rav1e/struct.Packet.html#structfield.rec)
against the specified colors. The GMS decoder plays no role in generation.
For wider material this quantizer offers no general lossless guarantee.

Use this `Cargo.toml`.

```toml
# SPDX-License-Identifier: AGPL-3.0-or-later
[workspace]

[package]
name = "av1-panels"
version = "0.1.0"
edition = "2024"
publish = false
license = "AGPL-3.0-or-later"

[dependencies]
rav1e = { version = "=0.8.1", default-features = false }
```

Save this source as `src/main.rs`. With Rust 1.101.0 run
`RAYON_NUM_THREADS=1 cargo run --release` in the temporary project.

```rust
// SPDX-License-Identifier: AGPL-3.0-or-later
use rav1e::prelude::*;

const COLORS: [[u8; 3]; 4] = [
    [32, 96, 160], [80, 144, 72], [160, 172, 212], [224, 128, 128],
];

fn main() {
    let mut header = None;
    for rotation in 0..3 {
        let mut cfg = EncoderConfig::with_speed_preset(10);
        cfg.width = 3840;
        cfg.height = 2160;
        cfg.bit_depth = 8;
        cfg.chroma_sampling = ChromaSampling::Cs420;
        cfg.pixel_range = PixelRange::Limited;
        cfg.color_description = Some(ColorDescription {
            color_primaries: ColorPrimaries::BT709,
            transfer_characteristics: TransferCharacteristics::BT709,
            matrix_coefficients: MatrixCoefficients::BT709,
        });
        cfg.quantizer = 32;
        cfg.low_latency = true;
        let mut ctx: Context<u8> = Config::default()
            .with_encoder_config(cfg).new_context().unwrap();
        let mut frame = ctx.new_frame();
        for (c, plane) in frame.planes.iter_mut().enumerate() {
            let shift = usize::from(c != 0);
            let w = 3840 >> shift;
            let stride = plane.cfg.stride;
            let data = plane.data_origin_mut();
            for y in 0..(2160 >> shift) {
                let i = rotation + if y < (1088 >> shift) { 0 } else { 2 };
                let row = &mut data[y * stride..][..w];
                row[..w / 2].fill(COLORS[i % 4][c]);
                row[w / 2..].fill(COLORS[(i + 1) % 4][c]);
            }
        }
        ctx.send_frame(frame).unwrap();
        ctx.flush();
        let packet = loop {
            match ctx.receive_packet() {
                Ok(packet) => break packet,
                Err(EncoderStatus::Encoded) => continue,
                Err(e) => panic!("missing keyframe {e:?}"),
            }
        };
        let reference = packet.rec.unwrap();
        for (c, plane) in reference.planes.iter().enumerate() {
            let step = if c == 0 { 1 } else { 2 };
            for y in 0..2160 / step {
                for x in 0..3840 / step {
                    let q = usize::from(x * step >= 1920) + 2 * usize::from(y * step >= 1088);
                    assert_eq!(plane.p(x, y), COLORS[(q + rotation) % 4][c]);
                }
            }
        }
        let record = ctx.container_sequence_header();
        assert_eq!(header.get_or_insert(record.clone()), &record);
        std::fs::write(format!("{rotation}.obu"), packet.data).unwrap();
    }
    std::fs::write("header.av1c", header.unwrap()).unwrap();
}
```
