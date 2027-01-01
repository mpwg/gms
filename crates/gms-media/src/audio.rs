// SPDX-License-Identifier: AGPL-3.0-or-later

//! PCM preparation with explicit channel positions and sample rates.

pub mod aac;
pub mod resample;

use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Left,
    Right,
    Center,
    Lfe,
    LeftSurround,
    RightSurround,
    Unknown,
}

/// Route complete interleaved frames to left and right floating-point PCM.
///
/// The 5.1 matrix omits LFE and uses ITU-R BS.775-4 Table 2 gains.
/// Preserve headroom above unity for later gain control.
pub fn downmix(input: &[f32], layout: &[Channel]) -> io::Result<Vec<[f32; 2]>> {
    use Channel::*;
    const GAIN: f32 = 7071.0 / 10000.0;
    let position = |speaker| {
        layout
            .iter()
            .position(|&s| s == speaker)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unknown channel layout"))
    };
    let left = position(Left)?;
    let right = position(Right)?;
    let other = match layout.len() {
        2 => None,
        6 => {
            position(Lfe)?;
            Some((
                position(Center)?,
                position(LeftSurround)?,
                position(RightSurround)?,
            ))
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported channel count",
            ));
        }
    };
    if input.is_empty()
        || !input.len().is_multiple_of(layout.len())
        || input.iter().any(|n| !n.is_finite())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected complete finite PCM frames",
        ));
    }
    let mut output = Vec::with_capacity(input.len() / layout.len());
    for frame in input.chunks_exact(layout.len()) {
        let mut pair = [frame[left], frame[right]];
        if let Some((center, ls, rs)) = other {
            pair[0] += GAIN * (frame[center] + frame[ls]);
            pair[1] += GAIN * (frame[center] + frame[rs]);
            if !pair[0].is_finite() || !pair[1].is_finite() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "PCM sum overflow",
                ));
            }
        }
        output.push(pair);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::{Channel::*, *};

    const LAYOUT: [Channel; 6] = [Left, Right, Center, Lfe, LeftSurround, RightSurround];

    #[test]
    fn separate_pulses_follow_the_reference_mixing_matrix() {
        let mut input = [0.0; 36];
        for i in 0..6 {
            input[i * 6 + i] = 0.25;
        }
        let actual = downmix(&input, &LAYOUT).unwrap();
        let expected = [
            [0.25, 0.0],
            [0.0, 0.25],
            [0.176775, 0.176775],
            [0.0, 0.0],
            [0.176775, 0.0],
            [0.0, 0.176775],
        ];
        assert_eq!(actual.len(), 6);
        for (frame, reference) in actual.iter().zip(expected) {
            for (&sample, expected) in frame.iter().zip(reference) {
                assert!((sample - expected).abs() <= 0.000001);
            }
        }
    }

    #[test]
    fn labels_determine_routing_and_summing_preserves_headroom() {
        let layout = [RightSurround, Center, Lfe, Left, LeftSurround, Right];
        let mix = downmix(&[0.0, 1.0, 1.0, 0.75, 0.0, -0.5], &layout).unwrap();
        assert!((mix[0][0] - 1.4571).abs() <= 0.000001);
        assert!((mix[0][1] - 0.2071).abs() <= 0.000001);
        let stereo = downmix(&[-0.125, 0.875, 0.5, 0.0], &[Right, Left]).unwrap();
        assert_eq!(stereo, [[0.875, -0.125], [0.0, 0.5]]);
    }

    #[test]
    fn anonymous_or_duplicate_positions_and_partial_frames_are_rejected() {
        for layout in [
            [Unknown; 6],
            [Left, Right, Center, Lfe, LeftSurround, Unknown],
            [Left, Right, Center, Lfe, LeftSurround, LeftSurround],
        ] {
            assert!(downmix(&[0.25; 6], &layout).is_err());
        }
        assert!(downmix(&[0.25; 5], &LAYOUT).is_err());
        assert!(downmix(&[], &[]).is_err());
        assert!(downmix(&[0.0, f32::NAN], &[Left, Right]).is_err());
        assert!(downmix(&[0.0, f32::INFINITY], &[Left, Right]).is_err());
    }
}
