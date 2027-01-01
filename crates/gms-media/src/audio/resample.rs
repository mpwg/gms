// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline stereo PCM sample-rate conversion for short reference clips.

use std::{f64::consts::PI, io};

// 48,000 / 44,100 reduces to 160 / 147. Each output time therefore
// needs just one of 147 fractional delays, independent of clip length.
const STEP: usize = 160;
const PHASES: usize = 147;
const RADIUS: usize = 80;

fn kernel(phase: usize) -> [f64; 2 * RADIUS] {
    // S. W. Smith, The Scientist and Engineer's Guide to DSP, ch. 16.
    // Center the Blackman-windowed sinc at the fractional sample time.
    // The 21 kHz cutoff leaves a transition band below the new Nyquist.
    let fraction = phase as f64 / PHASES as f64;
    std::array::from_fn(|tap| {
        let distance = tap as f64 - (RADIUS - 1) as f64 - fraction;
        let angle = PI * distance / RADIUS as f64;
        let window = 0.42 + 0.5 * angle.cos() + 0.08 * (2.0 * angle).cos();
        let x = 2.0 * PI * 21_000.0 * distance / 48_000.0;
        if x == 0.0 { 1.0 } else { window * x.sin() / x }
    })
}

/// Convert 48 kHz stereo to 44.1 kHz or copy 32, 44.1 or 48 kHz unchanged.
/// Accepts one nonempty, finite PCM clip of at most 60 seconds. Output
/// length rounds to the nearest frame, with ties rounded up. Frame zero
/// stays at time zero. Processing independent chunks would create edges.
/// Preserve headroom above unity and reject peaks that overflow `f32`.
pub fn stereo(input: &[[f32; 2]], from: u32, to: u32) -> io::Result<Vec<[f32; 2]>> {
    if !matches!(from, 32_000 | 44_100 | 48_000) || (from != to && (from, to) != (48_000, 44_100)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsupported stereo sample rates",
        ));
    }
    if input.is_empty()
        || input.len() > 60 * from as usize
        || !input.iter().flatten().all(|s| s.is_finite())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid stereo PCM clip",
        ));
    }
    if from == to {
        return Ok(input.to_vec());
    }

    let filters: Vec<_> = (0..PHASES).map(kernel).collect();
    // The time and length products fit even on 32-bit targets at 60 s.
    let count = (input.len() * PHASES + STEP / 2) / STEP;
    let mut output = Vec::with_capacity(count);
    for index in 0..count {
        let position = index * STEP;
        let center = position / PHASES;
        let weights = &filters[position % PHASES];
        let start = center.saturating_sub(RADIUS - 1);
        let end = (center + RADIUS + 1).min(input.len());
        let first = (RADIUS - 1).saturating_sub(center);

        // Truncate at the clip boundaries and normalize the actual taps
        // to retain unity DC gain without inventing samples outside the clip.
        let (mut left, mut right, mut gain) = (0.0, 0.0, 0.0);
        for (&[l, r], &weight) in input[start..end].iter().zip(&weights[first..]) {
            left += f64::from(l) * weight;
            right += f64::from(r) * weight;
            gain += weight;
        }
        let frame = [(left / gain) as f32, (right / gain) as f32];
        if !frame.iter().all(|s| s.is_finite()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "resampled PCM overflow",
            ));
        }
        output.push(frame);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    // Absolute full-scale limits, set for the reference converter. The
    // stopband bound means at least 60 dB peak attenuation at the test tones.
    const PASS_ERROR: f64 = 0.001;
    const STOP_PEAK: f64 = 0.001;
    const DC_ERROR: f32 = 0.000_001;

    #[test]
    fn one_second_preserves_the_times_and_channels_of_separate_impulses() {
        let mut input = vec![[0.0; 2]; 48_000];
        input[12_000][0] = 1.0;
        input[36_000][1] = -1.0;
        let output = stereo(&input, 48_000, 44_100).unwrap();
        assert_eq!(output.len(), 44_100);
        for (channel, expected) in [(0, 11_025), (1, 33_075)] {
            let (index, frame) = output
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a[channel].abs().total_cmp(&b[channel].abs()))
                .unwrap();
            assert_eq!(index, expected);
            assert_eq!(frame[1 - channel], 0.0);
            assert!(frame[channel].abs() > 0.8);
            assert_eq!(frame[channel].is_sign_negative(), channel == 1);
        }
    }

    fn tone(hz: f64, index: usize, rate: f64) -> f64 {
        (TAU * hz * index as f64 / rate).sin()
    }

    #[test]
    fn passband_matches_the_analytic_waveform_while_above_nyquist_is_suppressed() {
        for (pass, stop) in [(1000.0, 22_100.0), (20_000.0, 23_000.0)] {
            let input: Vec<_> = (0..4800)
                .map(|i| {
                    [
                        tone(pass, i, 48_000.0) as f32,
                        tone(stop, i, 48_000.0) as f32,
                    ]
                })
                .collect();
            let output = stereo(&input, 48_000, 44_100).unwrap();
            assert_eq!(output.len(), 4410);
            // Compare against a sine sampled directly on the destination
            // clock. Ignore transients within a few milliseconds of either end.
            let mut error = 0.0_f64;
            let mut peak = 0.0_f64;
            for (i, &[left, right]) in output.iter().enumerate().take(output.len() - 100).skip(100)
            {
                error = error.max((f64::from(left) - tone(pass, i, 44_100.0)).abs());
                peak = peak.max(f64::from(right).abs());
            }
            assert!(error < PASS_ERROR, "{pass} Hz error {error}");
            assert!(peak < STOP_PEAK, "{stop} Hz peak {peak}");
        }
    }

    #[test]
    fn dc_gain_is_unity_even_at_edges_and_lengths_round_half_up() {
        for (frames, expected) in [(1, 1), (80, 74), (81, 74), (160, 147), (1600, 1470)] {
            let input = vec![[0.25, -1.75]; frames];
            let output = stereo(&input, 48_000, 44_100).unwrap();
            assert_eq!(output.len(), expected);
            for [left, right] in output {
                assert!((left - 0.25).abs() <= DC_ERROR);
                assert!((right + 1.75).abs() <= DC_ERROR);
            }
        }
    }

    #[test]
    fn supported_equal_rates_preserve_bits_and_invalid_input_fails() {
        let input = [[-0.0, 0.125], [1.5, -2.0]];
        for rate in [32_000, 44_100, 48_000] {
            let output = stereo(&input, rate, rate).unwrap();
            assert_eq!(output, input);
            assert!(output[0][0].is_sign_negative());
        }
        for (from, to) in [(0, 0), (48_000, 0), (44_100, 48_000), (32_000, 44_100)] {
            assert!(stereo(&input, from, to).is_err());
        }
        assert!(stereo(&[], 48_000, 44_100).is_err());
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(stereo(&[[value, 0.0]], 48_000, 48_000).is_err());
            assert!(stereo(&[[0.0, value]], 48_000, 44_100).is_err());
        }
    }

    #[test]
    fn sixty_seconds_is_an_inclusive_limit() {
        let input = vec![[0.0; 2]; 2_880_001];
        assert_eq!(
            stereo(&input[..2_880_000], 48_000, 48_000).unwrap().len(),
            2_880_000
        );
        assert!(stereo(&input, 48_000, 48_000).is_err());
        assert!(stereo(&input, 48_000, 44_100).is_err());
    }
}
