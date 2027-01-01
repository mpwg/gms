// SPDX-License-Identifier: AGPL-3.0-or-later

//! Decide how to deliver a selected source using supplied device profiles.
//! A plan neither reserves resources nor establishes codec support.

use std::num::NonZeroU64;

/// A zero-based stream index scoped to a single source. Profile identifiers
/// must describe the full format to compare, including relevant constraints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Track<'a> {
    pub index: u32,
    pub profile: &'a str,
}

/// The caller resolves the exact source and tracks before planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection<'a> {
    pub source_id: u128,
    pub container: &'a str,
    /// Full original stream in bits per second. None denotes an unknown rate.
    pub bitrate: Option<NonZeroU64>,
    pub video: Track<'a>,
    pub audio: Option<Track<'a>>,
    pub subtitle: Option<Track<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subtitle<'a> {
    None,
    Copy(&'a str),
    BurnIn,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Disabled,
    #[default]
    Unsupported,
    Busy,
    Ready,
}

/// Each state accounts for global permission, support for this exact input
/// and output, and sufficient capacity for the proposed combination.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Processing {
    pub remux: Availability,
    pub audio: Availability,
    pub video: Availability,
    pub burn_in: Availability,
}

/// One complete combination accepted by the device and output container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target<'a> {
    pub container: &'a str,
    pub video: &'a str,
    pub audio: Option<&'a str>,
    pub subtitle: Subtitle<'a>,
    /// Total output bits per second when encoding, including copied streams.
    /// Direct play and remux always retain the original rate.
    pub encoded_bitrate: Option<NonZeroU64>,
    pub processing: Processing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method<'a> {
    DirectPlay,
    Remux,
    EncodeAudio {
        audio: &'a str,
    },
    EncodeVideo {
        video: &'a str,
        /// None preserves the selected audio, if present.
        encode_audio: Option<&'a str>,
        burn_in: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan<'a> {
    pub selection: Selection<'a>,
    pub container: &'a str,
    pub bitrate: Option<NonZeroU64>,
    pub method: Method<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Remux,
    Audio,
    Video,
    BurnIn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    Incompatible,
    BitrateLimit,
    UnknownBitrate,
    Disabled(Step),
    Unsupported(Step),
    Busy(Step),
}

impl Availability {
    fn require(self, step: Step) -> Result<(), Rejection> {
        match self {
            Self::Ready => Ok(()),
            Self::Disabled => Err(Rejection::Disabled(step)),
            Self::Unsupported => Err(Rejection::Unsupported(step)),
            Self::Busy => Err(Rejection::Busy(step)),
        }
    }
}

impl Plan<'_> {
    fn quality(&self) -> (u8, Option<NonZeroU64>) {
        let preservation = match self.method {
            Method::DirectPlay => 4,
            Method::Remux => 3,
            Method::EncodeAudio { .. } => 2,
            Method::EncodeVideo {
                encode_audio: None, ..
            } => 1,
            Method::EncodeVideo { .. } => 0,
        };
        (preservation, self.bitrate)
    }
}

/// Prefer original tracks, then the highest permitted rate. Input order
/// breaks ties. Use the per-stream upper bound from [`crate::bitrate::Limits`].
pub fn plan<'a>(
    selection: Selection<'a>,
    targets: &[Target<'a>],
    limit: Option<NonZeroU64>,
) -> Result<Plan<'a>, Rejection> {
    if selection.container.trim().is_empty() {
        return Err(Rejection::Incompatible);
    }
    let tracks = [Some(selection.video), selection.audio, selection.subtitle];
    for (index, track) in tracks.iter().enumerate() {
        if let Some(track) = track
            && (track.profile.trim().is_empty()
                || tracks[..index]
                    .iter()
                    .flatten()
                    .any(|t| t.index == track.index))
        {
            return Err(Rejection::Incompatible);
        }
    }
    let mut best: Option<Plan<'a>> = None;
    let mut blocked = None;
    let mut rate_error = None;
    for target in targets {
        match candidate(selection, target, limit) {
            Ok(output)
                if best
                    .as_ref()
                    .is_none_or(|plan| output.quality() > plan.quality()) =>
            {
                best = Some(output);
            }
            Ok(_) | Err(Rejection::Incompatible) => {}
            Err(reason @ (Rejection::BitrateLimit | Rejection::UnknownBitrate)) => {
                rate_error.get_or_insert(reason);
            }
            Err(reason) => {
                blocked.get_or_insert(reason);
            }
        }
    }
    best.ok_or(blocked.or(rate_error).unwrap_or(Rejection::Incompatible))
}

fn candidate<'a>(
    selection: Selection<'a>,
    target: &Target<'a>,
    limit: Option<NonZeroU64>,
) -> Result<Plan<'a>, Rejection> {
    if target.container.trim().is_empty()
        || target.video.trim().is_empty()
        || target.audio.is_some_and(|p| p.trim().is_empty())
    {
        return Err(Rejection::Incompatible);
    }
    let encode_audio = match (selection.audio, target.audio) {
        (None, None) => None,
        (Some(input), Some(output)) => (input.profile != output).then_some(output),
        _ => return Err(Rejection::Incompatible),
    };
    let burn_in = match (selection.subtitle, target.subtitle) {
        (None, Subtitle::None) => false,
        (Some(input), Subtitle::Copy(profile)) if input.profile == profile => false,
        (Some(_), Subtitle::BurnIn) => true,
        _ => return Err(Rejection::Incompatible),
    };
    // A lower rate for the same formats still requires encoding. A declared
    // audio conversion already includes the full cost of the copied video.
    let over_limit = limit.is_some_and(|max| selection.bitrate.is_none_or(|rate| rate > max));
    let video = burn_in
        || selection.video.profile != target.video
        || (over_limit && encode_audio.is_none() && target.encoded_bitrate.is_some());
    let encoding = video || encode_audio.is_some();
    let bitrate = if encoding {
        target.encoded_bitrate
    } else {
        selection.bitrate
    };
    if let (Some(rate), Some(max)) = (bitrate, limit)
        && rate > max
    {
        return Err(Rejection::BitrateLimit);
    }

    let remux = selection.container != target.container;
    let processing = target.processing;
    for (required, step, state) in [
        (video, Step::Video, processing.video),
        (burn_in, Step::BurnIn, processing.burn_in),
        (encode_audio.is_some(), Step::Audio, processing.audio),
        (remux, Step::Remux, processing.remux),
    ] {
        if required {
            state.require(step)?;
        }
    }
    // A disabled encoder may have no rate estimate. Report the blocked
    // step first, then require a known rate for any remaining bounded plan.
    if bitrate.is_none() && (encoding || limit.is_some()) {
        return Err(Rejection::UnknownBitrate);
    }
    let method = if video {
        Method::EncodeVideo {
            video: target.video,
            encode_audio,
            burn_in,
        }
    } else if let Some(audio) = encode_audio {
        Method::EncodeAudio { audio }
    } else if remux {
        Method::Remux
    } else {
        Method::DirectPlay
    };
    Ok(Plan {
        selection,
        container: target.container,
        bitrate,
        method,
    })
}
