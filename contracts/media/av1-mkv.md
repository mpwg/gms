<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# AV1, Opus and WebVTT marker movie

The [Rust fixture](../../crates/gms-media/tests/av1_mkv/mod.rs) builds a
1,531-byte Matroska v4 movie in memory from original GMS test pictures,
digital silence and the word `Marker`. It lasts 120 ms. Each cluster
contains one independent picture and two audio packets. A single caption
covers the middle picture. All timestamps start at zero on a shared
1 ms tick scale.

| Cluster PTS | Video input | Audio PTS | Caption | Cluster file offset |
| --- | --- | --- | --- | ---: |
| 0 ms | [0.obu](av1/0.obu), 338 bytes | 0 and 20 ms | None | 333 |
| 40 ms | [1.obu](av1/1.obu), 338 bytes | 40 and 60 ms | Marker | 705 |
| 80 ms | [2.obu](av1/2.obu), 340 bytes | 80 and 100 ms | None | 1094 |

## Track 1 · AV1 Main

The 3840×2160 input uses 8-bit 4:2:0 and limited-range BT.709 (1/1/1).
The four source regions meet at x = 1920 and y = 1088. Their initial
(Y′, Cb, Cr) values in reading order are (32, 96, 160), (80, 144, 72),
(160, 172, 212) and (224, 128, 128). Each successive picture rotates
the list one place left. These are input levels before lossy encoding.

[rav1e 0.8.1](https://docs.rs/rav1e/0.8.1/rav1e/struct.Context.html#method.container_sequence_header)
produced the pictures and the four-byte [configuration record](av1/header.av1c).
The [Matroska AV1 mapping](https://www.matroska.org/technical/codec_specs.html#v_av1)
uses that record directly in `CodecPrivate`.
Its bytes `81 1f 0c 00` follow [AV1-ISOBMFF §2.3](https://aomediacodec.github.io/av1-isobmff/#av1codecconfigurationbox-syntax).
Each keyframe retains its temporal delimiter, the same sequence header
and a sized frame OBU in the [AV1 low-overhead format](https://aomediacodec.github.io/av1-spec/#low-overhead-bitstream-format).

The AV1 stream leaves chroma sample position unspecified. The source
samples are centered in 2×2 luma cells. The Matroska `Colour` element
signals this explicitly with `ChromaSitingHorz` (0x55B7) and
`ChromaSitingVert` (0x55B8) both set to 2, the half-sample offsets in
[RFC 9559, Tables 13 and 14](https://www.rfc-editor.org/rfc/rfc9559.html#table-13).

## Track 2 · Opus

Every packet is the documented [Opus silence sequence](https://docs.discord.com/developers/topics/voice-connections#voice-data-interpolation)
`f8 ff fe`. Under [RFC 6716 §3.1](https://www.rfc-editor.org/rfc/rfc6716#section-3.1),
the first byte gives configuration 31, mono and one 20 ms frame.
The [Opus identification header](https://www.rfc-editor.org/rfc/rfc7845#section-5.1)
specifies 48 kHz, one channel, zero gain and mapping family zero.
There is no captured audio or encoder priming. Pre-skip and
`CodecDelay` are zero. The [Matroska Opus mapping](https://www.matroska.org/technical/codec_specs.html#a_opus)
specifies a separate 80 ms seek pre-roll.

## Track 3 · Forced English WebVTT

The [Matroska WebVTT mapping](https://www.matroska.org/technical/subtitles.html#webvtt)
stores `WEBVTT` in `CodecPrivate`. The English track has the forced flag
set and the default flag cleared. A cue points at its `BlockGroup` at
file offset 1068. Its block has relative timestamp zero and an explicit
`BlockDuration` of 40 ticks. Extraction must produce exactly
`WEBVTT\n\n00:00:00.040 --> 00:00:00.080\nMarker\n\n`.

Run `cargo test --locked -p gms-media --test av1_container`. The
[tests](../../crates/gms-media/tests/av1_container.rs) inspect the movie
through GMS and independently walk the [EBML elements](https://www.rfc-editor.org/rfc/rfc8794.html)
to verify the headers, packet boundaries and unchanged picture bytes.
Decoding, transcoding, HTTP delivery and client playback require separate
checks.
