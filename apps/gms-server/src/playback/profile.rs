// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4.0 DeviceProfile subset for copying AVC and AAC into HLS.

use gms_store::sources::Stream;
use serde::{Deserialize, de::IgnoredAny};
use uuid::Uuid;

#[derive(Default, Deserialize)]
#[serde(from = "Input")]
pub(super) struct DeviceProfile {
    pub(super) max_streaming_bitrate: Option<u32>,
    targets: Vec<Target>,
}

// DeviceProfile was previously ignored on the direct path. An unsupported
// shape must not turn a valid PlaybackInfo request into a JSON error.
#[derive(Deserialize)]
#[serde(untagged)]
enum Input {
    Profile {
        #[serde(rename = "MaxStreamingBitrate", alias = "maxStreamingBitrate")]
        bitrate: Option<i32>,
        #[serde(rename = "TranscodingProfiles", alias = "transcodingProfiles")]
        targets: Vec<Target>,
        #[serde(default, rename = "CodecProfiles", alias = "codecProfiles")]
        codecs: Vec<Conditions>,
        #[serde(default, rename = "ContainerProfiles", alias = "containerProfiles")]
        containers: Vec<Conditions>,
        #[serde(flatten)]
        conditions: Conditions,
    },
    Unsupported(IgnoredAny),
}

impl From<Input> for DeviceProfile {
    fn from(input: Input) -> Self {
        let Input::Profile {
            bitrate,
            targets,
            codecs,
            containers,
            conditions,
        } = input
        else {
            return Self::default();
        };
        // Codec profile conditions take precedence over a transcoding target.
        // This subset cannot prove conditional overrides safe for stream copy.
        if bitrate.is_some_and(|n| n <= 0)
            || !conditions.empty()
            || !codecs.iter().chain(&containers).all(Conditions::empty)
        {
            return Self::default();
        }
        Self {
            max_streaming_bitrate: bitrate.and_then(|n| n.try_into().ok()),
            targets,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Conditions {
    #[serde(alias = "conditions")]
    conditions: Vec<IgnoredAny>,
    #[serde(alias = "applyConditions")]
    apply_conditions: Vec<IgnoredAny>,
}

impl Conditions {
    fn empty(&self) -> bool {
        self.conditions.is_empty() && self.apply_conditions.is_empty()
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Target {
    #[serde(rename = "Type", alias = "type")]
    kind: String,
    #[serde(alias = "protocol")]
    protocol: String,
    #[serde(alias = "container")]
    container: String,
    #[serde(alias = "videoCodec")]
    video_codec: String,
    #[serde(alias = "audioCodec")]
    audio_codec: String,
    #[serde(alias = "maxAudioChannels")]
    max_audio_channels: Option<String>,
    #[serde(alias = "context", default = "streaming")]
    context: String,
    #[serde(alias = "transcodeSeekInfo", default = "automatic")]
    transcode_seek_info: String,
    #[serde(alias = "minSegments")]
    min_segments: i32,
    #[serde(alias = "segmentLength")]
    segment_length: i32,
    #[serde(alias = "estimateContentLength")]
    estimate_content_length: bool,
    #[serde(alias = "enableMpegtsM2TsMode")]
    enable_mpegts_m2_ts_mode: bool,
    #[serde(alias = "copyTimestamps")]
    copy_timestamps: bool,
    #[serde(flatten)]
    conditions: Conditions,
}

fn streaming() -> String {
    "Streaming".into()
}
fn automatic() -> String {
    "Auto".into()
}

fn includes(codecs: &str, required: &str) -> bool {
    codecs
        .split(',')
        .any(|entry| entry.trim().eq_ignore_ascii_case(required))
}

impl Target {
    fn supports(&self, channels: u32) -> bool {
        self.kind.eq_ignore_ascii_case("Video")
            && self.protocol.eq_ignore_ascii_case("hls")
            && self.container.eq_ignore_ascii_case("mp4")
            && includes(&self.video_codec, "h264")
            && includes(&self.audio_codec, "aac")
            && self.context.eq_ignore_ascii_case("Streaming")
            && self.transcode_seek_info.eq_ignore_ascii_case("Auto")
            && self.min_segments == 0
            && self.segment_length == 0
            && !self.estimate_content_length
            && !self.enable_mpegts_m2_ts_mode
            && !self.copy_timestamps
            && self.conditions.empty()
            && self
                .max_audio_channels
                .as_deref()
                .is_none_or(|limit| limit.parse::<u32>().is_ok_and(|max| channels <= max))
    }
}

fn only<T>(mut tracks: impl Iterator<Item = T>) -> Option<T> {
    let first = tracks.next()?;
    tracks.next().is_none().then_some(first)
}

pub(super) fn select(
    profile: &DeviceProfile,
    tracks: &[Stream],
    file: Uuid,
    audio: Option<i32>,
    max_channels: Option<u32>,
) -> Option<(u64, u64)> {
    // Match subtitles::available: indices include every embedded stream in
    // the selected file. The worker needs the original Matroska TrackNumbers.
    let tracks = tracks.iter().filter(|t| t.file_id == file);
    let video = only(tracks.clone().filter(|t| t.kind == "video"))?;
    let sound = match audio {
        Some(index) => tracks.clone().nth(usize::try_from(index).ok()?)?,
        None => {
            let sounds = tracks.clone().filter(|t| t.kind == "audio");
            only(sounds.clone()).or_else(|| only(sounds.filter(|t| t.is_default == Some(true))))?
        }
    };
    let channels = u32::try_from(sound.channels?).ok()?;
    let unique =
        |number| number > 0 && only(tracks.clone().filter(|t| t.number == number)).is_some();
    if video.codec.as_deref() != Some("V_MPEG4/ISO/AVC")
        || sound.kind != "audio"
        || sound.codec.as_deref() != Some("A_AAC")
        || !unique(video.number)
        || !unique(sound.number)
        || !(1..=2).contains(&channels)
        || max_channels.is_some_and(|max| channels > max)
        || !profile
            .targets
            .iter()
            .any(|target| target.supports(channels))
    {
        return None;
    }
    Some((video.number.try_into().ok()?, sound.number.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const FILE: Uuid = Uuid::from_u128(1);

    fn stream(number: i64, kind: &str, codec: &str) -> Stream {
        Stream {
            file_id: FILE,
            number,
            kind: kind.into(),
            codec: Some(codec.into()),
            channels: (kind == "audio").then_some(2),
            sample_rate: (kind == "audio").then_some(32_000),
            is_default: None,
            width: None,
            height: None,
            name: None,
            profile: None,
            language: None,
            forced: None,
            original: None,
        }
    }

    fn tracks() -> [Stream; 2] {
        [
            stream(4, "video", "V_MPEG4/ISO/AVC"),
            stream(8, "audio", "A_AAC"),
        ]
    }

    // Jellyfin 12.4.0 OpenAPI DeviceProfile and TranscodingProfile.
    fn wire() -> Value {
        json!({"TranscodingProfiles":[{
            "Type":"Video","Container":"mp4","Protocol":"hls",
            "VideoCodec":"h264","AudioCodec":"aac"
        }]})
    }

    fn profile(value: Value) -> DeviceProfile {
        serde_json::from_value(value).expect("unsupported profiles must still allow direct play")
    }

    #[test]
    fn explicit_hls_target_allows_stream_copy_with_empty_constraints() {
        let client = profile(json!({
            "name":"Test","unrelated":{"future":true},"maxStreamingBitrate":15000000,
            "codecProfiles":[{"type":"Video","conditions":[],"applyConditions":[]}],
            "containerProfiles":[],
            "transcodingProfiles":[{"type":"Audio"},{"type":"Video","protocol":"hls",
                "container":"mp4","videoCodec":"hevc,h264","audioCodec":"aac,ac3",
                "context":"Streaming","conditions":[],"maxAudioChannels":"2"}]
        }));
        assert_eq!(
            select(&client, &tracks(), FILE, None, Some(2)),
            Some((4, 8))
        );
        assert_eq!(client.max_streaming_bitrate, Some(15_000_000));
    }

    #[test]
    fn audio_index_counts_all_embedded_tracks_after_filtering_by_file() {
        let client = profile(wire());
        let mut other = stream(1, "video", "V_MPEG4/ISO/AVC");
        other.file_id = Uuid::from_u128(2);
        let tracks = [
            other,
            stream(2, "audio", "A_AAC"),
            stream(5, "subtitle", "S_TEXT/UTF8"),
            stream(7, "video", "V_MPEG4/ISO/AVC"),
            stream(15, "audio", "A_AAC"),
        ];
        assert_eq!(select(&client, &tracks, FILE, Some(0), None), Some((7, 2)));
        assert_eq!(select(&client, &tracks, FILE, Some(3), None), Some((7, 15)));
        for index in [-1, 1, 2, 4, 15] {
            assert_eq!(
                select(&client, &tracks, FILE, Some(index), None),
                None,
                "{index}"
            );
        }
        assert_eq!(
            select(&client, &tracks, Uuid::from_u128(2), None, None),
            None
        );
    }

    #[test]
    fn only_a_unique_default_can_disambiguate_multiple_audio_tracks() {
        let client = profile(wire());
        let mut tracks = Vec::from(tracks());
        assert_eq!(select(&client, &tracks, FILE, None, None), Some((4, 8)));
        tracks.push(stream(12, "audio", "A_AAC"));
        assert_eq!(select(&client, &tracks, FILE, None, None), None);
        tracks[2].is_default = Some(true);
        assert_eq!(select(&client, &tracks, FILE, None, None), Some((4, 12)));
        assert_eq!(select(&client, &tracks, FILE, Some(1), None), Some((4, 8)));
        tracks[1].is_default = Some(true);
        assert_eq!(select(&client, &tracks, FILE, None, None), None);
        tracks[2].codec = Some("A_OPUS".into());
        assert_eq!(select(&client, &tracks, FILE, Some(2), None), None);
    }

    #[test]
    fn an_explicit_index_cannot_disambiguate_duplicate_matroska_numbers() {
        let mut tracks = Vec::from(tracks());
        tracks.push(stream(8, "audio", "A_OPUS"));
        assert_eq!(select(&profile(wire()), &tracks, FILE, Some(1), None), None);
    }

    #[test]
    fn missing_ambiguous_or_unsupported_tracks_do_not_offer_copy() {
        let client = profile(wire());
        let mut tracks = Vec::from(tracks());
        assert_eq!(select(&client, &tracks, FILE, None, None), Some((4, 8)));
        assert_eq!(select(&client, &tracks[1..], FILE, None, None), None);
        assert_eq!(select(&client, &tracks[..1], FILE, None, None), None);
        tracks.push(stream(10, "video", "V_MPEGH/ISO/HEVC"));
        assert_eq!(select(&client, &tracks, FILE, None, None), None);
        tracks.pop();
        for invalid in [
            stream(4, "video", "avc1"),
            stream(4, "video", "V_MPEGH/ISO/HEVC"),
            stream(0, "video", "V_MPEG4/ISO/AVC"),
            stream(8, "video", "V_MPEG4/ISO/AVC"),
        ] {
            tracks[0] = invalid;
            assert_eq!(select(&client, &tracks, FILE, None, None), None);
        }
    }

    #[test]
    fn both_audio_limits_apply_without_implicitly_downmixing() {
        let mut tracks = tracks();
        let mut data = wire();
        data["TranscodingProfiles"][0]["MaxAudioChannels"] = json!("2");
        let client = profile(data);
        assert_eq!(select(&client, &tracks, FILE, None, Some(2)), Some((4, 8)));
        assert_eq!(select(&client, &tracks, FILE, None, Some(1)), None);
        for channels in [None, Some(0), Some(6)] {
            tracks[1].channels = channels;
            assert_eq!(select(&client, &tracks, FILE, None, None), None);
            assert_eq!(select(&profile(wire()), &tracks, FILE, None, None), None);
        }
    }

    #[test]
    fn incompatible_or_unsupported_requirements_are_not_silently_discarded() {
        assert_eq!(
            select(&profile(wire()), &tracks(), FILE, None, None),
            Some((4, 8))
        );
        for (field, value) in [
            ("Type", json!("Audio")),
            ("Protocol", json!("http")),
            ("Context", json!("Static")),
            ("Container", json!("ts")),
            ("VideoCodec", json!("h264x")),
            ("AudioCodec", json!("ac3")),
            ("AudioCodec", json!("")),
            ("MaxAudioChannels", json!("1")),
            ("MaxAudioChannels", json!("many")),
            ("Conditions", json!([{"Property":"Unknown"}])),
            ("EnableMpegtsM2TsMode", json!(true)),
            ("TranscodeSeekInfo", json!("Bytes")),
            ("SegmentLength", json!(10)),
            ("MinSegments", json!(3)),
        ] {
            let mut data = wire();
            data["TranscodingProfiles"][0][field] = value;
            assert_eq!(
                select(&profile(data), &tracks(), FILE, None, None),
                None,
                "{field}"
            );
        }
        for (field, value) in [
            (
                "CodecProfiles",
                json!([{"Type":"Video","Conditions":[{"Property":"VideoLevel"}]}]),
            ),
            (
                "CodecProfiles",
                json!([{"Type":"VideoAudio","ApplyConditions":[{}]}]),
            ),
            (
                "ContainerProfiles",
                json!([{"Type":"Video","Conditions":[{}]}]),
            ),
            ("MaxStreamingBitrate", json!(-1)),
        ] {
            let mut data = wire();
            data[field] = value;
            assert_eq!(
                select(&profile(data), &tracks(), FILE, None, None),
                None,
                "{field}"
            );
        }
    }

    #[test]
    fn malformed_or_unrecognized_profiles_cannot_disable_direct_play_or_grant_remux() {
        for value in [
            json!("legacy"),
            json!([]),
            json!({}),
            json!({"TranscodingProfiles":false}),
            json!({"DirectPlayProfiles":wire()["TranscodingProfiles"]}),
        ] {
            assert_eq!(select(&profile(value), &tracks(), FILE, None, None), None);
        }
    }
}
