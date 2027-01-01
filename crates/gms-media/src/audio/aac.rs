// SPDX-License-Identifier: AGPL-3.0-or-later

//! Raw stereo AAC access units and gapless sample accounting.

use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Lc,
    He,
}

#[derive(Debug)]
pub struct Encoded {
    pub profile: Profile,
    pub sample_rate: u32,
    pub channels: u16,
    pub config: Vec<u8>,
    pub priming: usize,
    pub padding: usize,
    pub frames: usize,
    pub packets: Vec<Vec<u8>>,
}

/// Encode at most one minute of normalized stereo PCM at the requested rate.
/// The caller selects an accepted profile and applies any necessary gain first.
pub fn encode(input: &[[f32; 2]], sample_rate: u32, profile: Profile) -> io::Result<Encoded> {
    use ruaac::{AacEncoder, EncoderOptions};
    if profile != Profile::Lc || !matches!(sample_rate, 44_100 | 48_000) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported stereo AAC target",
        ));
    }
    if input.is_empty()
        || input.len() > sample_rate as usize * 60
        || input.iter().flatten().any(|v| !(-1.0..=1.0).contains(v))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected up to 60 seconds of normalized stereo PCM",
        ));
    }
    let mut encoder = AacEncoder::new(&EncoderOptions::new(sample_rate, 2).bitrate(192_000))
        .map_err(io::Error::other)?;
    let mut planar = [0.0; 2048];
    let mut out = Vec::new();
    let mut packets = Vec::with_capacity(input.len().div_ceil(1024) + 1);
    for block in input.chunks(1024) {
        let n = block.len();
        for (i, &[left, right]) in block.iter().enumerate() {
            planar[i] = left;
            planar[n + i] = right;
        }
        if encoder
            .encode(&planar[..n * 2], &mut out)
            .map_err(io::Error::other)?
        {
            packets.push(std::mem::take(&mut out));
        }
    }
    while encoder.finish(&mut out).map_err(io::Error::other)? {
        packets.push(std::mem::take(&mut out));
    }
    let priming = encoder.priming();
    let padding = usize::try_from(encoder.padding()).map_err(io::Error::other)?;
    if packets.len() * 1024 != input.len() + priming + padding
        || encoder.channels() != 2
        || encoder.sample_rate() != sample_rate
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "inconsistent AAC stream parameters",
        ));
    }
    Ok(Encoded {
        profile: Profile::Lc,
        sample_rate: encoder.sample_rate(),
        channels: 2,
        config: encoder.config().to_bytes(),
        priming,
        padding,
        frames: input.len(),
        packets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_empty_nonfinite_and_overloaded_pcm_before_encoding() {
        for input in [
            &[][..],
            &[[f32::NAN, 0.]],
            &[[0., f32::INFINITY]],
            &[[1.01, 0.]],
            &[[0., -1.01]],
        ] {
            assert_eq!(
                encode(input, 48_000, Profile::Lc).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn does_not_resample_on_behalf_of_the_caller() {
        assert_eq!(
            encode(&[[0.0; 2]], 32_000, Profile::Lc).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }
}
