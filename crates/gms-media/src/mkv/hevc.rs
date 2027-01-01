// SPDX-License-Identifier: AGPL-3.0-or-later

//! Video-only Matroska v4 for short prevalidated UHD Main 10 sequences.
//! See contracts/media/hevc-mkv.md for the profile and independent controls.

use super::invalid;
use crate::video::Sample;
use std::io;

mod framing;
pub(crate) use framing::configuration;

const FRAME_MS: u32 = 40;

/// Split one bounded Annex B access unit without removing NAL headers or
/// emulation prevention bytes. Callers validate NAL types and contents.
pub(crate) fn units(data: &[u8]) -> io::Result<Vec<&[u8]>> {
    if data.len() > 4 * 1024 * 1024 {
        return Err(invalid("oversized HEVC access unit"));
    }
    let mut rest = data
        .strip_prefix(&[0, 0, 0, 1])
        .or_else(|| data.strip_prefix(&[0, 0, 1]))
        .ok_or_else(|| invalid("missing HEVC start code"))?;
    let mut result = Vec::new();
    loop {
        if result.len() == 8 {
            return Err(invalid("too many HEVC units"));
        }
        let next = rest.windows(3).position(|w| w == [0, 0, 1]);
        let nal = match next {
            Some(end) => rest[..end].strip_suffix(&[0]).unwrap_or(&rest[..end]),
            None => rest,
        };
        if nal.len() < 3 || nal[0] & 0x80 != 0 || nal[1] & 7 == 0 {
            return Err(invalid("invalid HEVC NAL header or missing payload"));
        }
        result.push(nal);
        let Some(end) = next else {
            return Ok(result);
        };
        rest = &rest[end + 3..];
    }
}

/// The caller checks decoded dimensions, HDR values and any HDR10+ payload.
/// Require identical parameter sets and independent pictures on a 25 Hz clock.
pub(crate) fn mux(samples: &[Sample<'_>]) -> io::Result<Vec<u8>> {
    if !(1..=8).contains(&samples.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected 1 to 8 HEVC pictures",
        ));
    }
    let mut pictures = Vec::<framing::Picture<'_>>::with_capacity(samples.len());
    for (i, sample) in samples.iter().enumerate() {
        if sample.pts != i as i64 * i64::from(FRAME_MS) * 10_000 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected 25 fps from timestamp zero",
            ));
        }
        let picture = framing::picture(sample.checked_bytes()?)?;
        if pictures
            .first()
            .is_some_and(|first| first.parameters != picture.parameters)
        {
            return Err(invalid("HEVC parameter sets changed"));
        }
        pictures.push(picture);
    }
    let config = framing::configuration(pictures[0].parameters)?;
    // With at most eight 4 MiB inputs and less than 4 KiB of EBML overhead,
    // every length fits a four-byte EBML size and every offset fits u32.
    let mut file =
        Vec::with_capacity(samples.iter().map(|s| s.expected_bytes).sum::<usize>() + 4096);
    element(&mut file, 0x1a45dfa3, |out| {
        uint(out, 0x4286, 1);
        uint(out, 0x42f7, 1);
        uint(out, 0x42f2, 4);
        uint(out, 0x42f3, 8);
        bytes(out, 0x4282, b"matroska");
        uint(out, 0x4287, 4);
        uint(out, 0x4285, 2);
    });
    element(&mut file, 0x18538067, |out| {
        let base = out.len();
        element(out, 0x1549a966, |out| {
            uint(out, 0x2ad7b1, 1_000_000);
            let duration = f64::from(FRAME_MS) * pictures.len() as f64;
            bytes(out, 0x4489, &duration.to_be_bytes());
            bytes(out, 0x4d80, b"GMS");
            bytes(out, 0x5741, b"GMS");
        });
        element(out, 0x1654ae6b, |out| {
            element(out, 0xae, |out| track(out, &config))
        });
        let offsets = cues(out, pictures.len());
        for (i, (picture, position)) in pictures.iter().zip(offsets).enumerate() {
            let offset = (out.len() - base) as u32;
            out[position..position + 4].copy_from_slice(&offset.to_be_bytes());
            element(out, 0x1f43b675, |out| {
                uint(out, 0xe7, i as u32 * FRAME_MS);
                element(out, 0xa3, |out| {
                    out.extend([0x81, 0, 0, 0x80]); // track 1, relative time 0, keyframe
                    for nal in picture.sei.into_iter().chain([picture.idr]) {
                        out.extend((nal.len() as u32).to_be_bytes());
                        out.extend_from_slice(nal);
                    }
                });
            });
        }
    });
    Ok(file)
}

// Put Cues before the clusters and backfill the segment-relative
// positions once known. Each picture starts its own cluster.
fn cues(out: &mut Vec<u8>, count: usize) -> Vec<usize> {
    let mut offsets = Vec::with_capacity(count);
    element(out, 0x1c53bb6b, |out| {
        for i in 0..count {
            element(out, 0xbb, |out| {
                uint(out, 0xb3, i as u32 * FRAME_MS);
                element(out, 0xb7, |out| {
                    uint(out, 0xf7, 1);
                    bytes(out, 0xf1, &[0; 4]);
                    offsets.push(out.len() - 4);
                });
            });
        }
    });
    offsets
}

fn track(out: &mut Vec<u8>, config: &[u8]) {
    uint(out, 0xd7, 1);
    uint(out, 0x73c5, 1);
    uint(out, 0x83, 1);
    uint(out, 0x9c, 0); // no lacing
    uint(out, 0x23e383, FRAME_MS * 1_000_000);
    bytes(out, 0x22b59c, b"und");
    bytes(out, 0x86, b"V_MPEGH/ISO/HEVC");
    bytes(out, 0x63a2, config);
    element(out, 0xe0, |out| {
        uint(out, 0x9a, 2); // progressive
        uint(out, 0xb0, 3840);
        uint(out, 0xba, 2160);
        element(out, 0x55b0, |out| {
            uint(out, 0x55b1, 9); // BT.2020 non-constant luminance
            uint(out, 0x55b2, 10);
            uint(out, 0x55b7, 2); // half-sample offset on both axes
            uint(out, 0x55b8, 2);
            uint(out, 0x55b9, 1); // narrow range
            uint(out, 0x55ba, 16); // PQ
            uint(out, 0x55bb, 9); // BT.2020 primaries
        });
    });
}

// RFC 8794 §§5–6. Write minimal IDs and reserve four octets for a known
// size so nested payloads are written once, directly into the result.
fn element(out: &mut Vec<u8>, id: u32, payload: impl FnOnce(&mut Vec<u8>)) {
    out.extend_from_slice(&id.to_be_bytes()[(id.leading_zeros() / 8) as usize..]);
    let position = out.len();
    out.extend([0; 4]);
    payload(out);
    let size = (out.len() - position - 4) as u32;
    out[position..position + 4].copy_from_slice(&(0x1000_0000 | size).to_be_bytes());
}

fn bytes(out: &mut Vec<u8>, id: u32, payload: &[u8]) {
    element(out, id, |out| out.extend_from_slice(payload));
}

fn uint(out: &mut Vec<u8>, id: u32, value: u32) {
    let start = (value.leading_zeros() as usize / 8).min(3);
    bytes(out, id, &value.to_be_bytes()[start..]);
}

#[cfg(test)]
mod tests;
