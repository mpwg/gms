// SPDX-License-Identifier: AGPL-3.0-or-later

//! #67. ISO/IEC 14496-3:2019 subparts 1 and 4, AAC-LC stereo, raw access
//! units. Symphonia 0.6.1 independently decodes the declared configuration.

use gms_media::audio::aac::{Encoded, Profile, encode};
use std::io::ErrorKind;
use symphonia_codec_aac::AacDecoder;
use symphonia_core::{
    codecs::audio::{
        AudioCodecParameters, AudioDecoder, AudioDecoderOptions, well_known::CODEC_ID_AAC,
    },
    packet::PacketRef,
    units::{Duration, Timestamp},
};

fn decode(
    encoded: &Encoded,
    rate: u32,
    frames: usize,
    asc: [u8; 2],
    padding: usize,
) -> Vec<[f32; 2]> {
    assert!(matches!(encoded.profile, Profile::Lc));
    assert_eq!(encoded.sample_rate, rate);
    assert_eq!(encoded.channels, 2);
    assert_eq!(encoded.config, asc);
    assert_eq!(encoded.frames, frames);
    assert_eq!(encoded.priming, 1024);
    assert_eq!(encoded.padding, padding);
    assert_eq!(
        encoded.packets.len() * 1024,
        encoded.priming + frames + padding
    );

    // Supply only the ASC so incorrect sample rates or channel layouts cannot
    // be hidden by separately seeding the decoder with the expected values.
    let mut params = AudioCodecParameters::new();
    params
        .for_codec(CODEC_ID_AAC)
        .with_extra_data(encoded.config.clone().into_boxed_slice());
    let mut decoder = AacDecoder::try_new(&params, &AudioDecoderOptions::default()).unwrap();
    let mut decoded = Vec::new();
    for (index, bytes) in encoded.packets.iter().enumerate() {
        assert!(!bytes.is_empty());
        let pts = Timestamp::new(i64::try_from(index).unwrap() * 1024);
        let packet = PacketRef::new(0, pts, Duration::new(1024), bytes);
        let block = decoder.decode_ref(&packet).unwrap();
        assert_eq!(block.spec().rate(), rate);
        assert_eq!(block.spec().channels().count(), 2);
        assert_eq!(block.frames(), 1024);
        let mut pcm = Vec::<f32>::new();
        block.copy_to_vec_interleaved(&mut pcm);
        assert_eq!(pcm.len(), 2048);
        assert!(pcm.iter().all(|sample| sample.is_finite()));
        decoded.extend_from_slice(pcm.as_chunks::<2>().0);
    }
    let trimmed = &decoded[encoded.priming..decoded.len() - encoded.padding];
    assert_eq!(trimmed.len(), frames);
    trimmed.to_vec()
}

fn assert_peak(pcm: &[[f32; 2]], channel: usize, expected: usize) {
    let (frame, peak) = pcm
        .iter()
        .map(|pair| pair[channel].abs())
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    eprintln!(
        "channel {channel}, expected frame {expected}, decoded frame {frame}, peak {peak:.6}"
    );
    assert!(peak > 0.10, "channel {channel} peak {peak} is too small");
    assert!(
        frame.abs_diff(expected) <= 2,
        "channel {channel} peak at {frame}, expected {expected}"
    );
}

#[test]
fn stereo_impulses_retain_their_channels_and_timing_at_48_khz() {
    let mut input = vec![[0.0; 2]; 8192];
    input[2048][0] = 0.8;
    input[5013][1] = 0.8;
    let encoded = encode(&input, 48_000, Profile::Lc).unwrap();
    let pcm = decode(&encoded, 48_000, 8192, [0x11, 0x90], 0);
    assert_peak(&pcm, 0, 2048);
    assert_peak(&pcm, 1, 5013);
}

#[test]
fn final_partial_block_survives_flushing_and_trimming_at_44_1_khz() {
    let mut input = vec![[0.0; 2]; 5003];
    input[4991][1] = 0.8;
    let encoded = encode(&input, 44_100, Profile::Lc).unwrap();
    let pcm = decode(&encoded, 44_100, 5003, [0x12, 0x10], 117);
    assert_peak(&pcm, 1, 4991);
}

#[test]
fn requesting_he_aac_never_silently_substitutes_lc() {
    let mut input = vec![[0.0; 2]; 2048];
    input[512][0] = 0.8;
    assert!(matches!(
        encode(&input, 48_000, Profile::He),
        Err(error) if error.kind() == ErrorKind::Unsupported
    ));
}
