<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# HDR10+ scene preservation

Use two independent neutral 3840×2160 Main 10 IDRs in an 80 ms MP4.
Both use narrow-range BT.2020 PQ, centered 4:2:0 and Cb = Cr = 512.
The [input writer](../../crates/gms-media/tests/hevc_vectors/mod.rs)
emits one [registered HDR10+ message](hdr10plus.md) before each IDR.
Compute luminance from (Y − 64)/876 via [BT.2100-3, Table 4](https://www.itu.int/dms_pubrec/itu-r/rec/bt/R-REC-BT.2100-3-202502-I%21%21PDF-E.pdf).
Each channel is neutral. All measured percentiles equal the mean and
the peak. Use the fixed values at indices 5 and 10 from [ST 2094-40,
§8.5.4](https://pub.smpte.org/pub/st2094-40/st2094-40-2020.pdf#page=10).

| Start in ms | Y | Luminance in cd/m² | Raw average MaxRGB and each MaxSCL |
|---:|---:|---:|---:|
| 0 | 509 | 99.913 | 999 |
| 40 | 636 | 401.455 | 4015 |

## Measurements

GMS 0.1.0, Rust 1.101.0, PostgreSQL 19.0 for the HTTP test.

- `cargo test --locked -p gms-server --test playback hdr10plus_original -- --ignored`
  requires a disposable cluster. The authenticated request selected the
  original HEVC video. All MP4 bytes and both messages matched. Changing
  one byte in the second expected T.35 registration failed this comparison.
- `cargo test --locked -p gms-media --test hevc dynamic::` checks the same
  MP4 against the Annex B source. Both [Matroska outputs](hevc-mkv.md)
  matched. The comparison reads EBML lengths, cluster timestamps and block
  contents independently. Both SEIs and IDR payloads matched the correct
  originals, and the parsed averages and maxima matched the table above.
  Decoding each IDR with the parameter sets from Matroska confirmed every
  Y, Cb and Cr sample against the reference values. Substituting the first
  IDR for the second at decode time failed the Y check at 40 ms.
- Removing the [sync sample table](https://developer.apple.com/documentation/quicktime-file-format/sync_sample_atom)
  and updating the enclosing sizes and chunk offset yielded byte-identical
  Matroska output. Scaling the movie by 0.5 on both axes with the track
  matrix unchanged was rejected.
- Corruptions of sample time, chunk boundaries, sync list, sample sizes,
  chunk mapping, length width, color, display matrix, duration, local
  reference or SEI length all failed. The raw input check also rejected a
  missing message, a wrong registration, a one-tick offset and an empty IDR.

## Scope

The input profile is one local `hvc1` track with one sample description,
one chunk and one to eight sync samples. An omitted `stss` marks every
sample as a sync sample. An explicit table must list all samples in order.
The [movie and track matrices](https://developer.apple.com/documentation/quicktime-file-format/matrices)
must both be identity matrices. The reader requires a 1 kHz movie and
track clock, 40 ms per picture, one complete `hvcC` and an explicit
`nclx` description. See [ISO BMFF](https://www.iso.org/standard/85596.html),
[registered boxes](https://mp4ra.org/registered-types/boxes)
and the [W3C HEVC format description](https://www.w3.org/TR/2026/DNOTE-webcodecs-hevc-codec-registration-20260608/).
The reader bounds each reconstructed picture to 4 MiB, total reads
to 34 MiB and box traversal to 128 boxes. It rejects edits, fragments,
composition offsets and additional tracks. Each picture is decoded for
validation. Its compressed image and metadata pass through unmodified.
This is a video-only module comparison. It does not measure display
tone mapping, E-AC-3 Atmos, HLS delivery or a native player.
