<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# AV1 Main 10-bit PQ keyframe reference

The [decoder](../../crates/gms-media/src/video/av1.rs) accepts one
visible 4:2:0 keyframe per call to `decode_hdr10`. It shares the
[8-bit decoder's framing and geometry limits](av1.md#input-boundary).
The [AV1 specification, v1.0.0 with Errata 1](https://aomediacodec.github.io/av1-spec/)
§§5.5 and 6.4 define the sequence header and color fields. Require Main
10-bit, limited range, BT.2020 primaries, ST 2084 PQ and BT.2020
non-constant luminance (9/16/9). Preserve the signalled chroma position
and return unpadded Y′, Cb and Cr planes with 10-bit codes in `u16`.
The 8-bit entry point continues to require limited BT.709.

## Expected pictures

Each synthetic 3840×2160 picture has four panels. Split luma at
(1920, 1088) and both chroma planes at (960, 544). Chroma is colocated
with the top left luma sample in each 2×2 cell. Use the following
Y′, Cb, Cr triples directly. Each plane exercises all four combinations
of its two low bits.

| Panel | Y′ | Cb | Cr |
| --- | ---: | ---: | ---: |
| A | 97 | 497 | 514 |
| B | 326 | 600 | 419 |
| C | 591 | 450 | 613 |
| D | 904 | 511 | 512 |

| Picture | PTS in 100 ns ticks | Upper left | Upper right | Lower left | Lower right |
| --- | ---: | --- | --- | --- | --- |
| [0](av1-hdr/0.obu) | 0 | A | B | C | D |
| [1](av1-hdr/1.obu) | 400000 | B | C | D | A |
| [2](av1-hdr/2.obu) | 800000 | C | D | A | B |

The [integration test](../../crates/gms-media/tests/av1.rs) requires
exact equality for all 37,324,800 visible samples and all timestamps.
The [filmcraft-av1 0.9.0 decoder](https://docs.rs/filmcraft-av1/0.9.0/filmcraft_av1/struct.Decoder.html)
uses no default features. These isolated keyframes exercise the HDR10
color signal. They carry no mastering-display or content-light metadata.
They do not test inter prediction, tone mapping, display output, hostile
entropy streams or real-time performance.

Run `cargo test --locked -p gms-media --test av1` and
`cargo test --locked -p gms-media --lib video::av1`.

## Configuration record

Each file starts with the temporal delimiter `12 00`, a 17-byte
sequence header OBU and one frame OBU. The sequence headers are identical.
The [configuration record](av1-hdr/header.av1c) follows the
[AV1 ISO media file format binding](https://aomediacodec.github.io/av1-isobmff/)
§§2.3.3–2.3.4. The bytes `81 1f 4e 00` signal version 1, Main, level
index 31, tier 0, high bit depth, 4:2:0 and chroma position 2, without
an initial presentation delay or extra OBUs. The generator writes this
record explicitly. For these inputs rav1e 0.8.1 returned `81 1f 4c 00`
from `container_sequence_header()`, indicating unknown chroma position.
Section 2.3.4 requires the record to match the sequence header.

## Reproduce the input data

Use the isolated [Cargo.toml from the SDR fixture](av1.md#reproduce-the-input-data)
in a fresh directory outside the workspace. Its only dependency is
[rav1e 0.8.1](https://docs.rs/rav1e/0.8.1/rav1e/struct.EncoderConfig.html)
(BSD-2-Clause, default features disabled). The generator uses an independent
10-bit input and a fresh encoder per frame. Before writing any unit it
compares every visible sample of the encoder's
[reconstruction](https://docs.rs/rav1e/0.8.1/rav1e/struct.Packet.html#structfield.rec)
to the input panel values. Exact reconstruction here applies only to
these panels at these settings.

Save this source as `src/main.rs`. With Rust 1.101.0 run
`RAYON_NUM_THREADS=1 cargo run --release` in the temporary project.
Expect 340, 345 and 344 bytes for the three units and four for the record.

```rust
// SPDX-License-Identifier: AGPL-3.0-or-later
use rav1e::prelude::*;

const COLORS: [[u16; 3]; 4] = [
    [97, 497, 514], [326, 600, 419], [591, 450, 613], [904, 511, 512],
];

fn main() {
    let mut sequence = None;
    for rotation in 0..3 {
        let mut cfg = EncoderConfig::with_speed_preset(10);
        cfg.width = 3840;
        cfg.height = 2160;
        cfg.bit_depth = 10;
        cfg.chroma_sampling = ChromaSampling::Cs420;
        cfg.chroma_sample_position = ChromaSamplePosition::Colocated;
        cfg.pixel_range = PixelRange::Limited;
        cfg.color_description = Some(ColorDescription {
            color_primaries: ColorPrimaries::BT2020,
            transfer_characteristics: TransferCharacteristics::SMPTE2084,
            matrix_coefficients: MatrixCoefficients::BT2020NCL,
        });
        cfg.quantizer = 1;
        cfg.low_latency = true;
        let mut ctx: Context<u16> = Config::default()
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
        assert_eq!(&packet.data[..4], &[0x12, 0, 0x0a, 15]);
        let header = &packet.data[4..19];
        assert_eq!(sequence.get_or_insert(header.to_vec()), header);
        // Main, level index 31, tier 0. 10-bit 4:2:0, colocated.
        assert_eq!(&header[..4], &[0, 0, 0, 0xfa]);
        assert_eq!(&header[10..], &[0x50, 0x91, 0, 0x95, 0x40]);
        std::fs::write(format!("{rotation}.obu"), packet.data).unwrap();
    }
    std::fs::write("header.av1c", [0x81, 0x1f, 0x4e, 0x00]).unwrap();
}
```

## MP4 comparison

The [MP4 writer](../../crates/gms-media/tests/av1_mp4/mod.rs)
stores each sequence header and frame OBU as a sync sample. It omits
the temporal delimiter under [AV1-ISOBMFF §2.4](https://aomediacodec.github.io/av1-isobmff/#sampleformat).
Use a 1 kHz clock, a 40 ms interval and one local chunk. The `av1C`
record has no additional OBUs. The `nclx` box carries the range and
color description independently.

GMS 0.1.0 recognized Main and 10-bit depth in the record. The three
MP4 sync samples matched the input OBUs without delimiters, and the
decoder read Y′ values 97, 326 and 591 at the top left. The authenticated
Direct Play request returned the entire file unchanged. Record parsing
does not establish that the coded frames match the declared format.

- `cargo test --locked -p gms-media --test av1 --test av1_mp4`
- `cargo test --locked -p gms-server --test playback hdr_av1_original -- --ignored`
  with a disposable PostgreSQL cluster.
