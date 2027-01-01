// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_types::bitrate::{Access, Limits};
use gms_types::playback::{
    Availability, Method, Plan, Processing, Rejection, Selection, Step, Subtitle, Target, Track,
    plan,
};
use std::num::NonZeroU64;

const SOURCE: Selection<'static> = Selection {
    source_id: 57,
    container: "mkv",
    bitrate: NonZeroU64::new(60_000_000),
    video: Track {
        index: 0,
        profile: "hevc-main10",
    },
    audio: Some(Track {
        index: 1,
        profile: "aac",
    }),
    subtitle: None,
};

fn compatible() -> Target<'static> {
    Target {
        container: "mkv",
        video: "hevc-main10",
        audio: Some("aac"),
        subtitle: Subtitle::None,
        encoded_bitrate: None,
        processing: Processing::default(),
    }
}

#[test]
fn container_only_change_copies_both_tracks_at_the_source_rate() {
    let mut target = compatible();
    target.container = "mp4";
    target.processing.remux = Availability::Ready;
    assert_eq!(
        plan(SOURCE, &[target], None),
        Ok(Plan {
            selection: SOURCE,
            container: "mp4",
            bitrate: NonZeroU64::new(60_000_000),
            method: Method::Remux,
        })
    );
}

#[test]
fn selected_german_truehd_is_encoded_instead_of_switching_to_english_aac() {
    let english = Track {
        index: 1,
        profile: "aac",
    };
    let german = Track {
        index: 2,
        profile: "truehd",
    };
    let mut target = compatible();
    target.encoded_bitrate = NonZeroU64::new(56_000_000);
    target.processing.audio = Availability::Ready;
    let mut selection = Selection {
        audio: Some(german),
        ..SOURCE
    };
    let output = plan(selection, &[target], None).unwrap();
    assert_eq!(output.method, Method::EncodeAudio { audio: "aac" });
    assert_eq!(output.selection, selection);
    assert_eq!(output.bitrate, NonZeroU64::new(56_000_000));
    selection.audio = Some(english);
    assert_eq!(
        plan(selection, &[target], None).unwrap().method,
        Method::DirectPlay
    );
}

#[test]
fn selected_pgs_cannot_be_dropped_when_video_encoding_is_disabled() {
    let selection = Selection {
        subtitle: Some(Track {
            index: 3,
            profile: "pgs",
        }),
        ..SOURCE
    };
    let mut target = compatible();
    target.subtitle = Subtitle::BurnIn;
    target.processing.burn_in = Availability::Ready;
    target.processing.video = Availability::Disabled;
    assert_eq!(
        plan(selection, &[compatible(), target], None),
        Err(Rejection::Disabled(Step::Video))
    );
    target.processing.video = Availability::Ready;
    target.encoded_bitrate = NonZeroU64::new(30_000_000);
    let output = plan(selection, &[target], None).unwrap();
    assert_eq!(output.selection, selection);
    assert_eq!(
        output.method,
        Method::EncodeVideo {
            video: "hevc-main10",
            encode_audio: None,
            burn_in: true,
        }
    );
    target.subtitle = Subtitle::Copy("pgs");
    assert_eq!(
        plan(selection, &[target], None).unwrap().method,
        Method::DirectPlay
    );
}

fn remote_limit() -> Option<NonZeroU64> {
    Limits {
        app: NonZeroU64::new(8_000_000),
        account_remote: NonZeroU64::new(20_000_000),
    }
    .for_stream(Access::Remote)
}

fn encoded(bps: u64) -> Target<'static> {
    let mut target = compatible();
    target.video = "h264-high";
    target.encoded_bitrate = NonZeroU64::new(bps);
    target.processing.video = Availability::Ready;
    target
}

#[test]
fn chooses_the_highest_available_target_within_both_limits() {
    let high = encoded(20_000_000);
    let medium = encoded(8_000_000);
    let low = encoded(4_000_000);
    for targets in [
        [compatible(), high, low, medium],
        [medium, low, high, compatible()],
    ] {
        let output = plan(SOURCE, &targets, remote_limit()).unwrap();
        assert_eq!(output.selection, SOURCE);
        assert_eq!(output.bitrate, NonZeroU64::new(8_000_000));
        assert_eq!(
            output.method,
            Method::EncodeVideo {
                video: "h264-high",
                encode_audio: None,
                burn_in: false
            }
        );
    }
    let mut busy = medium;
    busy.processing.video = Availability::Busy;
    assert_eq!(
        plan(SOURCE, &[busy, low], remote_limit()).unwrap().bitrate,
        NonZeroU64::new(4_000_000)
    );
}

#[test]
fn denied_downscale_cannot_fall_back_to_the_original_or_block_direct_play() {
    let mut disabled = encoded(8_000_000);
    disabled.processing.video = Availability::Disabled;
    let targets = [disabled, compatible()];
    assert_eq!(
        plan(SOURCE, &targets, remote_limit()),
        Err(Rejection::Disabled(Step::Video))
    );
    let small = Selection {
        bitrate: NonZeroU64::new(4_000_000),
        ..SOURCE
    };
    let original = plan(small, &targets, remote_limit()).unwrap();
    assert_eq!(original.method, Method::DirectPlay);
    assert_eq!(original.bitrate, NonZeroU64::new(4_000_000));
}

#[test]
fn two_streams_each_fit_the_remote_limit_without_pooling_their_rates() {
    let limits = Limits {
        app: None,
        account_remote: NonZeroU64::new(20_000_000),
    };
    for source_id in [57, 58] {
        let selection = Selection {
            source_id,
            bitrate: NonZeroU64::new(15_000_000),
            ..SOURCE
        };
        let output = plan(
            selection,
            &[compatible()],
            limits.for_stream(Access::Remote),
        )
        .unwrap();
        assert_eq!(output.method, Method::DirectPlay);
        assert_eq!(output.selection.source_id, source_id);
        assert_eq!(
            plan(selection, &[compatible()], remote_limit()),
            Err(Rejection::BitrateLimit)
        );
    }
}

#[test]
fn remux_cannot_reduce_the_rate_even_when_the_codec_is_unchanged() {
    let mut target = compatible();
    target.container = "mp4";
    target.processing.remux = Availability::Ready;
    assert_eq!(
        plan(SOURCE, &[target], remote_limit()),
        Err(Rejection::BitrateLimit)
    );
    target.encoded_bitrate = remote_limit();
    assert_eq!(
        plan(SOURCE, &[target], remote_limit()),
        Err(Rejection::Unsupported(Step::Video))
    );
    target.processing.video = Availability::Ready;
    let output = plan(SOURCE, &[target], remote_limit()).unwrap();
    assert!(matches!(output.method, Method::EncodeVideo { .. }));
    assert_eq!(output.bitrate, NonZeroU64::new(8_000_000));
}

#[test]
fn a_combined_conversion_checks_every_required_step() {
    let selection = Selection {
        subtitle: Some(Track {
            index: 3,
            profile: "pgs",
        }),
        ..SOURCE
    };
    let mut target = encoded(8_000_000);
    target.container = "mp4";
    target.audio = Some("opus");
    target.subtitle = Subtitle::BurnIn;
    target.processing.burn_in = Availability::Busy;
    target.processing.audio = Availability::Disabled;
    target.processing.remux = Availability::Unsupported;
    let decide = |target| plan(selection, &[target], remote_limit());
    assert_eq!(decide(target), Err(Rejection::Busy(Step::BurnIn)));
    target.processing.burn_in = Availability::Ready;
    assert_eq!(decide(target), Err(Rejection::Disabled(Step::Audio)));
    target.processing.audio = Availability::Ready;
    assert_eq!(decide(target), Err(Rejection::Unsupported(Step::Remux)));
    target.processing.remux = Availability::Ready;
    let output = decide(target).unwrap();
    assert_eq!(output.selection, selection);
    assert_eq!(output.container, "mp4");
    assert_eq!(
        output.method,
        Method::EncodeVideo {
            video: "h264-high",
            encode_audio: Some("opus"),
            burn_in: true,
        }
    );
}

#[test]
fn no_candidate_missing_tracks_and_unknown_rates_fail_closed() {
    assert_eq!(plan(SOURCE, &[], None), Err(Rejection::Incompatible));
    let no_audio = Target {
        audio: None,
        ..compatible()
    };
    assert_eq!(
        plan(SOURCE, &[no_audio], None),
        Err(Rejection::Incompatible)
    );
    let blank = Target {
        container: "",
        ..compatible()
    };
    assert_eq!(plan(SOURCE, &[blank], None), Err(Rejection::Incompatible));
    let duplicate = Selection {
        audio: Some(Track {
            index: 0,
            profile: "aac",
        }),
        ..SOURCE
    };
    assert_eq!(
        plan(duplicate, &[compatible()], None),
        Err(Rejection::Incompatible)
    );
    let unknown = Selection {
        bitrate: None,
        ..SOURCE
    };
    assert_eq!(
        plan(unknown, &[compatible()], remote_limit()),
        Err(Rejection::UnknownBitrate)
    );
    assert_eq!(
        plan(unknown, &[compatible()], None).unwrap().method,
        Method::DirectPlay
    );
    assert_eq!(
        plan(SOURCE, &[encoded(0)], None),
        Err(Rejection::UnknownBitrate)
    );
}

#[test]
fn original_and_copy_outrank_unnecessary_conversions() {
    let mut remux = compatible();
    remux.container = "mp4";
    remux.processing.remux = Availability::Ready;
    let mut audio = encoded(58_000_000);
    audio.video = "hevc-main10";
    audio.audio = Some("opus");
    audio.processing.audio = Availability::Ready;
    let video = encoded(60_000_000);
    let targets = [video, audio, remux, compatible()];
    assert_eq!(
        plan(SOURCE, &targets, None).unwrap().method,
        Method::DirectPlay
    );
    assert_eq!(
        plan(SOURCE, &targets[..3], None).unwrap().method,
        Method::Remux
    );
    assert_eq!(
        plan(SOURCE, &targets[..2], None).unwrap().method,
        Method::EncodeAudio { audio: "opus" }
    );
}
