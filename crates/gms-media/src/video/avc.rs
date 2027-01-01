// SPDX-License-Identifier: AGPL-3.0-or-later

use super::hdr::Frame8;
use h264r_common::{
    frame::{ChromaLocation, FrameView},
    params::sps,
};
use h264r_encoder::{Encoder, EncoderConfig, Preset, RateControl};
use std::io;

pub mod decode;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    ConstrainedBaseline,
    High10,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Target {
    pub width: usize,
    pub height: usize,
    pub profile: Profile,
    pub fps: u32,
    pub bitrate_bps: u32,
}

#[derive(Debug)]
pub struct Encoded {
    pub target: Target,
    pub packets: Vec<Packet>,
}

#[derive(Debug)]
pub struct Packet {
    pub pts: i64,
    pub data: Vec<u8>,
}

pub enum BurnIn<'a> {
    Ass(&'a crate::subtitle::ass::Track),
    Pgs {
        track: &'a crate::subtitle::pgs::Track,
        forced_only: bool,
    },
}

/// Apply the selected overlay at the original timestamp of each frame.
pub fn encode_burned(frames: &[Frame8], target: Target, burn: BurnIn<'_>) -> io::Result<Encoded> {
    batch(frames, target, Some(burn))
}

/// Encode up to two seconds of contiguous 1080p25 SDR into Annex B.
/// Enforce the average bitrate over the complete batch, headers included.
pub fn encode(frames: &[Frame8], target: Target) -> io::Result<Encoded> {
    batch(frames, target, None)
}

fn batch(frames: &[Frame8], target: Target, burn: Option<BurnIn<'_>>) -> io::Result<Encoded> {
    let config = configuration(target)?;
    validate(frames, target)?;
    let mut budget =
        u64::from(target.bitrate_bps) * frames.len() as u64 / (8 * u64::from(target.fps));
    let mut encoder = Encoder::new(config).map_err(io::Error::other)?;
    let mut packets = Vec::with_capacity(frames.len());
    for frame in frames {
        let painted = match &burn {
            Some(BurnIn::Pgs { track, forced_only }) => Some(track.burn(frame, *forced_only)?),
            Some(BurnIn::Ass(track)) => Some(track.burn(frame)?),
            None => None,
        };
        let frame = painted.as_ref().unwrap_or(frame);
        let view = FrameView::I420 {
            width: frame.width as u32,
            height: frame.height as u32,
            y: &frame.y,
            y_stride: frame.width,
            u: &frame.cb,
            u_stride: frame.width / 2,
            v: &frame.cr,
            v_stride: frame.width / 2,
        };
        encoder.send(view, frame.pts).map_err(io::Error::other)?;
        let packet = encoder
            .receive()
            .ok_or_else(|| invalid("missing AVC access unit"))?;
        if packet.pts != frame.pts || packet.data.is_empty() {
            return Err(invalid("unexpected AVC output"));
        }
        budget = budget
            .checked_sub(packet.data.len() as u64)
            .ok_or_else(|| invalid("AVC batch exceeds bitrate budget"))?;
        packets.push(Packet {
            pts: packet.pts,
            data: packet.data,
        });
    }
    encoder.flush().map_err(io::Error::other)?;
    if encoder.receive().is_some() {
        return Err(invalid("unexpected delayed AVC output"));
    }
    Ok(Encoded { target, packets })
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn configuration(target: Target) -> io::Result<EncoderConfig> {
    if target.profile != Profile::ConstrainedBaseline
        || (target.width, target.height, target.fps) != (1920, 1080, 25)
        || !(1_000..=8_000_000).contains(&target.bitrate_bps)
        || !target.bitrate_bps.is_multiple_of(1000)
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported AVC target",
        ));
    }
    let mut config = EncoderConfig::new(target.width as u32, target.height as u32);
    config.profile = sps::Profile::ConstrainedBaseline;
    config.color.chroma_location = ChromaLocation::Center;
    config.fps_num = target.fps;
    config.fps_den = 1;
    config.fixed_frame_rate = true;
    config.gop_length = target.fps;
    config.b_frames = 0;
    config.num_refs = 1;
    config.preset = Preset::FastScreen;
    config.threads = 1;
    config.annexb = true;
    config.rate_control = RateControl::Abr {
        bitrate_kbps: target.bitrate_bps / 1000,
    };
    Ok(config)
}

fn validate(frames: &[Frame8], target: Target) -> io::Result<()> {
    if frames.is_empty() || frames.len() > 50 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected 1 to 50 frames",
        ));
    }
    let pixels = target.width * target.height;
    for (i, frame) in frames.iter().enumerate() {
        if frame.width != target.width
            || frame.height != target.height
            || frame.y.len() != pixels
            || frame.cb.len() != pixels / 4
            || frame.cr.len() != pixels / 4
            || frames[0].pts.checked_add(i as i64 * 400_000) != Some(frame.pts)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid 1080p25 frame or timestamp",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::hdr::SdrColor;
    const TARGET: Target = Target {
        width: 1920,
        height: 1080,
        fps: 25,
        profile: Profile::ConstrainedBaseline,
        bitrate_bps: 8_000_000,
    };
    fn neutral(pts: i64) -> Frame8 {
        Frame8 {
            width: 1920,
            height: 1080,
            pts,
            color: SdrColor::Bt709Limited,
            y: vec![128; 1920 * 1080],
            cb: vec![128; 960 * 540],
            cr: vec![128; 960 * 540],
        }
    }

    #[test]
    fn rejects_empty_input_wrong_geometry_short_planes_and_timestamp_overflow() {
        let invalid = |frames: &[Frame8]| {
            assert_eq!(
                encode(frames, TARGET).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        };
        invalid(&[]);
        invalid(&[Frame8 {
            width: usize::MAX,
            ..neutral(0)
        }]);
        invalid(&[Frame8 {
            cb: Vec::new(),
            ..neutral(0)
        }]);
        invalid(&[Frame8 {
            cr: Vec::new(),
            ..neutral(0)
        }]);
        invalid(&[Frame8 {
            y: Vec::new(),
            ..neutral(0)
        }]);
        invalid(&[neutral(10), neutral(400_009)]);
        invalid(&[neutral(i64::MAX), neutral(i64::MIN)]);
    }

    #[test]
    fn refuses_unsupported_targets_without_relabelling_the_output() {
        let frame = neutral(0);
        for target in [
            Target {
                width: 1280,
                ..TARGET
            },
            Target {
                height: 720,
                ..TARGET
            },
            Target { fps: 0, ..TARGET },
            Target {
                bitrate_bps: 0,
                ..TARGET
            },
            Target {
                bitrate_bps: 8_000_001,
                ..TARGET
            },
        ] {
            assert_eq!(
                encode(std::slice::from_ref(&frame), target)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::Unsupported
            );
        }
    }

    #[test]
    fn headers_alone_exceed_a_five_byte_stream_budget() {
        let target = Target {
            bitrate_bps: 1_000,
            ..TARGET
        };
        assert_eq!(
            encode(&[neutral(0)], target).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
