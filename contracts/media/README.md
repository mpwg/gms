<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Media profile comparisons

The isolated processing tests cover [PCM and AAC-LC](audio.md),
[Main 10 decoding and conversion](hevc-vectors.md), [AVC decoding](decode-avc.md),
[HEVC SDR decoding](hevc-sdr.md), [AV1 SDR](av1.md), [AV1 PQ](av1-hdr.md),
[Matroska AV1 input](av1-mkv.md),
[AV1 conversion and synchronization](adaptation.md),
[HDR10+ scene preservation](hdr-scenes.md),
[Dolby Vision 8.1 fallback](dv81.md#hdr10-only-target),
[4K to 1080p scaling](scale.md), [HDR10 to SDR conversion](hdr.md)
and [1080p25 AVC encoding](avc.md). A selected [ASS script](ass.md)
or [PGS picture](pgs.md) can be composited into an SDR batch.
The worker currently exposes only the remux path described below.

The [Direct Play HTTP test](../../apps/gms-server/tests/playback/subtitle_delivery.rs)
uses a synthetic two-second 64×48 MKV. Select German SRT, forced English
WebVTT, French ASS and forced Japanese SUP separately. Each text file
contains two cues. Check the original sidecar bytes, including text,
timing and flags, and compare the entire video with its original after
each selection. A negative control omits the SUP filename's forced
marker. The object flag inside the SUP does not mark the entire track.

Run this test against a disposable PostgreSQL cluster using
`cargo test --locked -p gms-server --test playback subtitle_delivery -- --ignored`.

## Container inspection

The [media crate](../../crates/gms-media/src/lib.rs) reads MP4 and MKV
metadata from a seekable input. Both parsers take a byte budget. They skip
media payloads except for bounded metadata such as chapter titles.
Run `cargo test --locked -p gms-media` for the Rust-generated examples.

- MP4 inspection reads track descriptions, color information, QuickTime
  and Nero chapters, classic sample tables and compact sample sizes.
  Classic tables use decode time. An implicit sync table yields a sample
  of chunk starts. Fragment indexes use the presentation time declared
  in `tfra` and point to the `moof` header. Edit lists are not applied.
- Matroska inspection reads EBML tracks, colors, chapters and cue points.
  Absent language and track flags follow Matroska defaults. A missing cue
  table produces an empty list.

These are container observations. Verifying payloads, pixel output and
playback requires independent measurements.

## Selected-track remux

The [remux API](../../crates/gms-media/src/remux.rs) converts a narrow
Matroska profile into a fragmented MP4 initialization section and
independently addressable fragments. Use Matroska track numbers and a
start time in nanoseconds. This is a library operation. It does not
decode media or expose an HLS endpoint.

```sh
cargo test --locked -p gms-media remux
cargo test --locked -p xtask --test remux_fixture --test remux
cargo run --locked -p xtask --bin remux_fixture -- target/pulses.mkv
```

The [source fixture](../../xtask/src/bin/remux_fixture.rs) has eight
one-second IDR frames and two mono AAC-LC tracks at 32 kHz. A spectral
pulse on line 7 identifies track 2 at zero. Track 3 starts one second
later with a pulse on line 15. Only complete 32 ms audio packets fit,
so the second track ends at 7.976 s. The command requires a new file.

The [comparison](../../xtask/tests/remux.rs) strips the Matroska
`SimpleBlock` headers and independently resolves MP4 sample offsets
and sizes from `moof` and `trun`. The four-byte AVC lengths and raw AAC
access units stay intact. The test compares every timestamp and packet,
including all 218 packets of track 3, then checks the other selection.
The MP4 clocks are 90 kHz for video and the sample rate for audio.
The first video sample in each fragment is a sync frame. Sequential
fragments partition packets by start time. A new seek includes the
packet spanning the chosen sync frame with its original timestamp.
For a four-second seek that packet starts at 3.976 s.

The reader accepts finite, unlaced, constant-duration blocks. This
profile requires AVC Baseline with one IDR or P slice per picture, no
reordering and four-byte lengths. AAC-LC requires one or two channels,
1024 samples per packet and exact, consecutive nanosecond timestamps.
Display transformations, codec delay and incompatible selected tracks
fail before initialization. Codec headers and framing checks do not
establish decodability. The reader limits inspection to 16 MiB and
262,144 elements. Each compressed sample is at most 16 MiB and each
complete fragment including headers is at most 64 MiB.

References include [Matroska](https://www.rfc-editor.org/rfc/rfc9559.html),
[codec mappings](https://www.matroska.org/technical/codec_specs.html),
[H.264](https://www.itu.int/rec/T-REC-H.264-202408-I/en),
[AAC](https://www.iso.org/standard/76383.html),
[fragmented MP4](https://www.rfc-editor.org/rfc/rfc8216.html#section-3.3)
and the [ISO BMFF byte stream format](https://www.w3.org/TR/mse-byte-stream-format-isobmff/).

## HLS delivery and crash isolation

The [server checks](../../apps/gms-server/tests/playback/hls.rs) exercise
GMS 0.1.0, PostgreSQL 19 and a separate worker with the eight-second
fixture above. They use the Jellyfin 12.4.0 playback fields and read
the relative URLs from the returned media playlist. The initialization
section declares AVC and AAC. Two four-second segments contain four
original IDRs each, with 94 then 124 packets from the late audio track.
Seeking on one device replaces only that device's URLs. The new first
audio packet starts at 3.976 s. Another device retains its current
fragment. The tests also check stop before the first GET, replacement
during admission, permission boundaries, pings and expiry.

An additional Linux arm64 run in OrbStack used separate server, worker
and PostgreSQL 19.0 containers. The worker had no network interface
outside loopback and no server credentials. Both services mounted the
same synthetic series data read-only. Only the private socket directory
was writable by the worker.

- A 32-minute episode with one AVC and one AAC track returned a
  1,068-byte initialization section and 480 four-second segments.
  At 960 seconds the replacement playlist contained 240 segments. Its
  first fragment matched the old fragment 240 except for the sequence
  number. Both were 3,804 bytes. The old URL and a stopped initialization
  request returned 404.
- During HLS playback an administrator started downloading the original
  MKV at 96 KiB/s. The worker was killed after 102,400 bytes. A new
  password login returned 200 and the next HLS segment returned 503
  with no bytes. The original download returned 200 and all 1,382,640
  bytes matched the source.
- After restart the previous initialization URL returned 404. A fresh
  request produced 480 segments with a byte-identical first fragment.
  The worker keeps no fragment files to recover or delete.

These are HTTP and packet checks. They do not measure native player
compatibility. See [configuration and requests](../../docs/development.md#hls-playback).

## Running the comparison

`profiles` compares a Rust module's observations with independent reference
values. It reads JSON and emits one JSON report. It does not open media files,
run codecs, approve modules or measure real-time performance.

Run from the workspace root. The first command shows every missing sample.
The second loads synthetic references without making any observations.

```sh
cargo run --locked -p xtask --bin profiles
cargo run --locked -p xtask --bin profiles -- contracts/media/example.json
```

To exercise the comparison, submit a deliberately short result on stdin.

```sh
cargo run --locked -p xtask --bin profiles -- contracts/media/example.json - <<'JSON'
{
  "scope": "synthetic",
  "module": "vector-test",
  "version": "1",
  "observations": [{
    "sample": "hevc8", "version": "1", "track": "v1", "stage": "decode",
    "result": {"units": [{"pts_ns": 0, "data": "10eb"}]}
  }]
}
JSON
```

The `hevc8/v1` decode cell reports `mismatch` at index 1. The corresponding
`hevc10/v1` cell stays `untested`. A valid report exits successfully even when
it contains gaps or mismatches. Input errors exit unsuccessfully without a
report. Either input can be a file or `-` for stdin, once per invocation.

## Samples and references

[required.json](required.json) is compiled into the CLI. Each case fixes a
container and required tracks. Each track has an ID, kind, exact profile,
external flag (default false) and decoder issue number. Add separate rows
for new bit depths, channel layouts and Dolby Vision profiles. Every missing
track remains in `rows` and appears in `open`, including when the entire case
is absent. The requirements are independent of the supplied samples.

Use [example.json](example.json) as the manifest template. For an actual
measurement, use `scope` = `media` in both inputs. Keep the inputs outside
version control and use public identifiers. The report repeats sample metadata
and reasons. Retain the exact source revision and independent reference
procedure under `source`, `version` and `oracle`, and the permitted use under
`rights`. Change the version when the source bytes or the oracle changes.
The CLI checks these fields for presence. The operator must verify provenance,
rights and independence.

Each sample identifies a required case by `id` and `container`. Each track's
`id`, `profile`, `language`, `default`, `forced` and `external` form its detection
reference. An empty `references` list supplies only that reference. For other
stages add one reference per stage and target. Each reference contains a
non-empty ordered `units` array. Use the same representation on both sides.

| Stage | Target | Reference unit |
| --- | --- | --- |
| `detect` | Omit | Header fields specified below |
| `original` | Omit | One complete byte sequence at time zero. Identify the whole file, sidecar or exact original track in the oracle. Include every extension byte for Atmos and DTS:X. |
| `remux` | Container from the required matrix, currently `mp4` or `mkv` | Each original packet payload in order, after documented packaging normalization |
| `decode` | Omit | Each complete output frame, PCM block or decoded subtitle in presentation order |
| `filter` | Filter and output profile | Each filtered frame or PCM block |
| `encode` | Encoder profile and settings | Each encoded access unit. The matrix covers video and audio encoders only. |
| `segment` | Delivery profile | Each initialization or media segment in playlist order |

A unit pairs a signed integer presentation time `pts_ns` in nanoseconds with
`data`. Supply raw bytes as lowercase hexadecimal or a precomputed SHA-256
digest as `sha256:` followed by 64 lowercase hex digits. Compare like with
like. The CLI compares the supplied values exactly, including times, order
and count. Generate observations with Rust. For real tests, document time
conversion, channel order, pixel layout, colour metadata, padding and digest
coverage in the oracle. An isolated packet or sampled pixel cannot establish
a full-file or complete-frame comparison.

## Measurements and results

Use one run per module build. The top-level `version` identifies that build.
Each observation must match the sample ID, sample version, track, stage and
target of one cell. Omit unmeasured cells. Duplicate, stale or unmatched
observations are errors. Supply one of the following shapes for `result`.

- `{"header":{"container":"mkv","profile":"HEVC Main 8-bit 3840x2160 SDR","language":"und","default":true,"forced":false,"external":false}}` compares all six properties for detection.
- `{"units":[{"pts_ns":0,"data":"10eb"}]}` compares the complete sequence with its independent reference. An empty observed array reports a mismatch.
- `{"missing":"no Main 10 decoder"}` records a known gap and its reason. The issue number comes from the matrix.

Each column lists cells by target. `verified` means that the supplied values
matched in this scope. `mismatch` records a difference, with expected and
actual counts and the first differing zero-based index for sequences.
`missing`, `untested` and `not_applicable` never count as verified.
If an active native codec was identified, set `native_codec` on that
observation to its name and version. The report records `excluded` and
`values_match` separately. The CLI cannot detect omitted dependencies.
Every release still needs the build, licence, runtime and image checks in
[#58](https://github.com/mpwg/gms/issues/58). No cell implies release approval.

## Synthetic controls and follow-up work

The version 1 controls are hand-specified values for testing the comparator.
They contain no encoded media. For the two luma frames, black and white
alternate at 25 Hz. Their 8-bit values are 16 and 235, and their 10-bit values
are 64 and 940 in big-endian order. The filter control rounds 125.5 to 126.
The audio extension controls use an arbitrary second byte. They make dropped
bytes observable without representing a codec bitstream.

| Input | Expected track selection in order |
| --- | --- |
| `avc` | H.264 und default, AAC en default, external SRT de forced |
| `hevc8` | HEVC und default, AC-3 de default, DTS en, ASS de default, PGS fr forced |
| `remux4k` | HEVC Main 10 HDR10 und default, TrueHD en default, DTS-HD MA fr |
| `av1` | AV1 und default, Opus de default, WebVTT en forced |

Run `cargo test --locked -p xtask --test profiles` for the
[comparison tests](../../xtask/tests/profiles.rs) for
[#57](https://github.com/mpwg/gms/issues/57) and
[#12](https://github.com/mpwg/gms/issues/12). The table records the
`synthetic` controls at sample version 1 and, for observations, module
`vector-test` version 1. The inventory checks run without observations.

| Case | Result of the control | Evidence still needed |
| --- | --- | --- |
| #57 T1 | Both synthetic 8-bit luma units match. Main 10 stays untested in this control. | Matching 8-bit HEVC source. The [Main 10 comparison](hevc-vectors.md) covers a separate elementary stream. |
| #57 T2, #12 T2 | AVC and AAC packet markers match for MKV. Reordering, a byte change or a 1 ns timestamp change fails. Unknown target containers are rejected. AV1 and Opus stay untested. | An actual remux into a compatible container and comparison of every packet |
| #57 T3 | With a matching header, one observed frame instead of two yields the first difference at index 1. | Repeat the [single-byte HEVC truncation](hevc-vectors.md) inside the required containers. |
| #57 T4 | The two track tables retain all eight streams. The Rust sidecar matcher supplies SRT language and flags. A changed flag, language or PGS location fails the comparison. | Complete MP4 and MKV samples with the listed streams and independent measurements |
| #57 T5 | Removing each of the six tracks from `remux4k` and `av1` individually opens its own row. Removing both samples also exposes the gaps. | The corresponding 4K samples and per-stage measurements |
| #12 T1 | The Main 10 header and four original markers match independently of any decoder. | Identification and original delivery of the same Main 10 MKV |
| #12 T3 | A declared native codec excludes the result even when both luma units match. | Dependency and runtime audit of the actual candidate in #58 |

The [generated editions](../../xtask/tests/editions.rs) use constrained
baseline H.264 and mono AAC at 32 kHz. Their measurements do not transfer to
the High profile and stereo AAC at 48 kHz required by `avc`. All real
media cells remain open until measured with matching licensed sources.
The following references identify follow-up work for the report.

| Work | Follow-up | Format references |
| --- | --- | --- |
| Detection, original delivery and remux | #38, #39, #42, #54, #63 | ISO/IEC 14496-12 and [Matroska RFC 9559](https://www.rfc-editor.org/rfc/rfc9559.html) |
| HEVC Main 10, other video profiles, HDR transforms and H.264 output | #69–72, #75, #76 | [H.265](https://www.itu.int/itu-t/recommendations/rec.aspx?rec=H.265), [H.264](https://www.itu.int/itu-t/recommendations/rec.aspx?rec=H.264), [AV1](https://aomediacodec.github.io/av1-spec/) |
| TrueHD, PCM processing, AAC output and remaining audio profiles | #65–68 | ISO/IEC 14496-3, [FLAC RFC 9639](https://www.rfc-editor.org/rfc/rfc9639.html), [Opus RFC 6716](https://www.rfc-editor.org/rfc/rfc6716.html). Vendor extensions need their own authorized vectors. |
| Subtitle rendering and HLS | #73, #74, #64 | [WebVTT](https://www.w3.org/TR/webvtt1/) and [HLS RFC 8216](https://www.rfc-editor.org/rfc/rfc8216.html) |
