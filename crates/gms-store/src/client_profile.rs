// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device profiles reported to Jellyfin 12.4.0's /Sessions/Capabilities/Full.
//! These declarations describe the client and grant no playback permissions.

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::IntoDeserializer};
use uuid::Uuid;

mod input;
use input::{Object, ProfileList};

/// Read a nullable `DeviceProfile` field on a full capability report.
pub fn optional_profile<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<DeviceProfile>, D::Error> {
    let profile = Option::<Object<DeviceProfile>>::deserialize(deserializer)?;
    Ok(profile.map(|Object(profile)| profile))
}

/// A client declaration with defaults applied only to omitted fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct DeviceProfile {
    #[serde(alias = "name", skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(
        alias = "id",
        skip_serializing_if = "Option::is_none",
        serialize_with = "profile_id"
    )]
    id: Option<Uuid>,
    #[serde(alias = "maxStreamingBitrate", skip_serializing_if = "Option::is_none")]
    max_streaming_bitrate: Option<i32>,
    #[serde(alias = "maxStaticBitrate", skip_serializing_if = "Option::is_none")]
    max_static_bitrate: Option<i32>,
    #[serde(
        alias = "musicStreamingTranscodingBitrate",
        skip_serializing_if = "Option::is_none"
    )]
    music_streaming_transcoding_bitrate: Option<i32>,
    #[serde(
        alias = "maxStaticMusicBitrate",
        skip_serializing_if = "Option::is_none"
    )]
    max_static_music_bitrate: Option<i32>,
    #[serde(alias = "directPlayProfiles")]
    direct_play_profiles: ProfileList<DirectPlayProfile>,
    #[serde(alias = "transcodingProfiles")]
    transcoding_profiles: ProfileList<TranscodingProfile>,
    #[serde(alias = "containerProfiles")]
    container_profiles: ProfileList<ContainerProfile>,
    #[serde(alias = "codecProfiles")]
    codec_profiles: ProfileList<CodecProfile>,
    #[serde(alias = "subtitleProfiles")]
    subtitle_profiles: ProfileList<SubtitleProfile>,
}

impl Default for DeviceProfile {
    fn default() -> Self {
        Self {
            name: None,
            id: None,
            max_streaming_bitrate: Some(8_000_000),
            max_static_bitrate: Some(8_000_000),
            music_streaming_transcoding_bitrate: Some(128_000),
            max_static_music_bitrate: Some(8_000_000),
            direct_play_profiles: ProfileList::default(),
            transcoding_profiles: ProfileList::default(),
            container_profiles: ProfileList::default(),
            codec_profiles: ProfileList::default(),
            subtitle_profiles: ProfileList::default(),
        }
    }
}

fn profile_id<S: Serializer>(id: &Option<Uuid>, serializer: S) -> Result<S::Ok, S::Error> {
    id.as_ref().map(Uuid::as_simple).serialize(serializer)
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct DirectPlayProfile {
    #[serde(alias = "container")]
    container: String,
    #[serde(alias = "audioCodec", skip_serializing_if = "Option::is_none")]
    audio_codec: Option<String>,
    #[serde(alias = "videoCodec", skip_serializing_if = "Option::is_none")]
    video_codec: Option<String>,
    #[serde(rename = "Type", alias = "type", deserialize_with = "case_insensitive")]
    kind: DlnaProfileType,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct TranscodingProfile {
    #[serde(alias = "container")]
    container: String,
    #[serde(rename = "Type", alias = "type", deserialize_with = "case_insensitive")]
    kind: DlnaProfileType,
    #[serde(alias = "videoCodec")]
    video_codec: String,
    #[serde(alias = "audioCodec")]
    audio_codec: String,
    #[serde(alias = "protocol", deserialize_with = "case_insensitive")]
    protocol: MediaStreamProtocol,
    #[serde(alias = "estimateContentLength")]
    estimate_content_length: bool,
    #[serde(alias = "enableMpegtsM2TsMode")]
    enable_mpegts_m2_ts_mode: bool,
    #[serde(alias = "transcodeSeekInfo", deserialize_with = "case_insensitive")]
    transcode_seek_info: TranscodeSeekInfo,
    #[serde(alias = "copyTimestamps")]
    copy_timestamps: bool,
    #[serde(alias = "context", deserialize_with = "case_insensitive")]
    context: EncodingContext,
    #[serde(alias = "enableSubtitlesInManifest")]
    enable_subtitles_in_manifest: bool,
    #[serde(alias = "maxAudioChannels", skip_serializing_if = "Option::is_none")]
    max_audio_channels: Option<String>,
    #[serde(alias = "minSegments")]
    min_segments: i32,
    #[serde(alias = "segmentLength")]
    segment_length: i32,
    #[serde(alias = "breakOnNonKeyFrames", skip_serializing_if = "Option::is_none")]
    break_on_non_key_frames: Option<bool>,
    #[serde(alias = "conditions")]
    conditions: ProfileList<ProfileCondition>,
    #[serde(alias = "enableAudioVbrEncoding", default = "enabled")]
    enable_audio_vbr_encoding: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct ContainerProfile {
    #[serde(rename = "Type", alias = "type", deserialize_with = "case_insensitive")]
    kind: DlnaProfileType,
    #[serde(alias = "conditions")]
    conditions: ProfileList<ProfileCondition>,
    #[serde(alias = "container", skip_serializing_if = "Option::is_none")]
    container: Option<String>,
    #[serde(alias = "subContainer", skip_serializing_if = "Option::is_none")]
    sub_container: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct CodecProfile {
    #[serde(rename = "Type", alias = "type", deserialize_with = "case_insensitive")]
    kind: CodecType,
    #[serde(alias = "conditions")]
    conditions: ProfileList<ProfileCondition>,
    #[serde(alias = "applyConditions")]
    apply_conditions: ProfileList<ProfileCondition>,
    #[serde(alias = "codec", skip_serializing_if = "Option::is_none")]
    codec: Option<String>,
    #[serde(alias = "container", skip_serializing_if = "Option::is_none")]
    container: Option<String>,
    #[serde(alias = "subContainer", skip_serializing_if = "Option::is_none")]
    sub_container: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct SubtitleProfile {
    #[serde(alias = "format", skip_serializing_if = "Option::is_none")]
    format: Option<String>,
    #[serde(alias = "method", deserialize_with = "case_insensitive")]
    method: SubtitleDeliveryMethod,
    #[serde(alias = "didlMode", skip_serializing_if = "Option::is_none")]
    didl_mode: Option<String>,
    #[serde(alias = "language", skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    #[serde(alias = "container", skip_serializing_if = "Option::is_none")]
    container: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct ProfileCondition {
    #[serde(alias = "condition", deserialize_with = "case_insensitive")]
    condition: ProfileConditionType,
    #[serde(alias = "property", deserialize_with = "case_insensitive")]
    property: ProfileConditionValue,
    #[serde(alias = "value", skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    #[serde(alias = "isRequired", default = "enabled")]
    is_required: bool,
}

fn enabled() -> bool {
    true
}

fn case_insensitive<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    let mut name = String::deserialize(deserializer)?;
    name.make_ascii_lowercase();
    T::deserialize(name.into_deserializer())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all(deserialize = "lowercase"))]
enum DlnaProfileType {
    #[default]
    Audio,
    Video,
    Photo,
    Subtitle,
    Lyric,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum MediaStreamProtocol {
    #[default]
    Http,
    Hls,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all(deserialize = "lowercase"))]
enum TranscodeSeekInfo {
    #[default]
    Auto,
    Bytes,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all(deserialize = "lowercase"))]
enum EncodingContext {
    #[default]
    Streaming,
    Static,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all(deserialize = "lowercase"))]
enum CodecType {
    #[default]
    Video,
    VideoAudio,
    Audio,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all(deserialize = "lowercase"))]
enum SubtitleDeliveryMethod {
    #[default]
    Encode,
    Embed,
    External,
    Hls,
    Drop,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all(deserialize = "lowercase"))]
enum ProfileConditionType {
    #[default]
    Equals,
    NotEquals,
    LessThanEqual,
    GreaterThanEqual,
    EqualsAny,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all(deserialize = "lowercase"))]
enum ProfileConditionValue {
    #[default]
    AudioChannels,
    AudioBitrate,
    AudioProfile,
    Width,
    Height,
    Has64BitOffsets,
    PacketLength,
    VideoBitDepth,
    VideoBitrate,
    VideoFramerate,
    VideoLevel,
    VideoProfile,
    VideoTimestamp,
    IsAnamorphic,
    RefFrames,
    NumAudioStreams,
    NumVideoStreams,
    IsSecondaryAudio,
    VideoCodecTag,
    IsAvc,
    IsInterlaced,
    AudioSampleRate,
    AudioBitDepth,
    VideoRangeType,
    NumStreams,
    VideoRotation,
}

#[cfg(test)]
mod tests {
    //! Synthetic profiles from unmodified Jellyfin 12.4.0, POST
    //! /Sessions/Capabilities/Full followed by GET /Sessions, and its OpenAPI schema.

    use super::{DeviceProfile, optional_profile};
    use serde_json::{Value, json};

    fn canonical(input: Value) -> Value {
        let profile: DeviceProfile = serde_json::from_value(input).unwrap();
        serde_json::to_value(profile).unwrap()
    }

    #[test]
    fn a_named_profile_gets_bitrate_limits_and_empty_lists() {
        assert_eq!(
            canonical(json!({"Name": "Example"})),
            json!({
                "Name": "Example",
                "MaxStreamingBitrate": 8_000_000,
                "MaxStaticBitrate": 8_000_000,
                "MusicStreamingTranscodingBitrate": 128_000,
                "MaxStaticMusicBitrate": 8_000_000,
                "DirectPlayProfiles": [],
                "TranscodingProfiles": [],
                "ContainerProfiles": [],
                "CodecProfiles": [],
                "SubtitleProfiles": []
            })
        );
    }

    #[test]
    fn empty_entries_get_the_defaults_for_their_profile_kind() {
        let output = canonical(json!({
            "DirectPlayProfiles": [{}], "TranscodingProfiles": [{}],
            "ContainerProfiles": [{}], "CodecProfiles": [{}], "SubtitleProfiles": [{}]
        }));
        assert!(output.get("Name").is_none());
        assert_eq!(
            output["DirectPlayProfiles"],
            json!([{"Container":"","Type":"Audio"}])
        );
        assert_eq!(
            output["TranscodingProfiles"],
            json!([{
                "Container": "", "Type": "Audio", "VideoCodec": "", "AudioCodec": "",
                "Protocol": "http", "EstimateContentLength": false, "EnableMpegtsM2TsMode": false,
                "TranscodeSeekInfo": "Auto", "CopyTimestamps": false, "Context": "Streaming",
                "EnableSubtitlesInManifest": false, "MinSegments": 0, "SegmentLength": 0,
                "Conditions": [], "EnableAudioVbrEncoding": true
            }])
        );
        assert_eq!(
            output["ContainerProfiles"],
            json!([{"Type":"Audio","Conditions":[]}])
        );
        assert_eq!(
            output["CodecProfiles"],
            json!([{"Type":"Video","Conditions":[],"ApplyConditions":[]}])
        );
        assert_eq!(output["SubtitleProfiles"], json!([{"Method":"Encode"}]));
    }

    #[test]
    fn null_bitrate_is_omitted_while_the_id_and_default_condition_are_normalized() {
        let output = canonical(json!({
            "Id": "6bd2e290-3136-4567-9642-3717995fc50e",
            "MaxStreamingBitrate": null,
            "TranscodingProfiles": [{"BreakOnNonKeyFrames":true}],
            "CodecProfiles": [{"Conditions":[{}]}]
        }));
        assert!(output.get("MaxStreamingBitrate").is_none());
        assert_eq!(output["Id"], "6bd2e2903136456796423717995fc50e");
        assert_eq!(
            output["TranscodingProfiles"][0]["BreakOnNonKeyFrames"],
            true
        );
        assert_eq!(
            output["CodecProfiles"][0]["Conditions"],
            json!([{
                "Condition":"Equals","Property":"AudioChannels","IsRequired":true
            }])
        );
    }

    #[test]
    fn client_aliases_preserve_direct_play_and_subtitles_without_unrecognized_fields() {
        let output = canonical(json!({
            "name": "Screen", "maxStreamingBitrate": 5_000_000, "Extra": {"unexpected":true},
            "directPlayProfiles": [{
                "type":"vIDeo","container":"mp4,mkv","videoCodec":"h264","audioCodec":"aac",
                "Extra": {"unexpected":true}
            }],
            "subtitleProfiles": [{"format":"srt","method":"external"}]
        }));
        assert_eq!(output["Name"], "Screen");
        assert_eq!(output["MaxStreamingBitrate"], 5_000_000);
        assert!(output.get("Extra").is_none());
        assert_eq!(
            output["DirectPlayProfiles"],
            json!([{
                "Container":"mp4,mkv","AudioCodec":"aac","VideoCodec":"h264","Type":"Video"
            }])
        );
        assert_eq!(
            output["SubtitleProfiles"],
            json!([{"Format":"srt","Method":"External"}])
        );
    }

    #[test]
    fn hls_protocol_stays_lowercase_and_codec_conditions_default_to_required() {
        let output = canonical(json!({
            "Name":"Pod",
            "transcodingProfiles":[{"type":"Video","container":"mp4","protocol":"HLS","audioCodec":"aac","videoCodec":"h264"}],
            "codecProfiles":[{"type":"Video","codec":"h264","conditions":[
                {"property":"videolevel","condition":"lessthanequal","value":"42"}
            ]}]
        }));
        assert_eq!(output["TranscodingProfiles"][0]["Protocol"], "hls");
        assert_eq!(output["TranscodingProfiles"][0]["VideoCodec"], "h264");
        assert_eq!(
            output["CodecProfiles"],
            json!([{
                "Type":"Video","Codec":"h264","ApplyConditions":[],
                "Conditions":[{"Property":"VideoLevel","Condition":"LessThanEqual","Value":"42","IsRequired":true}]
            }])
        );
        assert_eq!(canonical(output.clone()), output);
    }

    #[test]
    fn invalid_typed_fields_are_rejected() {
        for invalid in [
            json!({"DirectPlayProfiles":[{"Type":"Something"}]}),
            json!({"TranscodingProfiles":[{"Protocol":"other"}]}),
            json!({"CodecProfiles":[{"Type":"Photo"}]}),
            json!({"ContainerProfiles":[{"Conditions":[{"Property":"other"}]}]}),
            json!({"SubtitleProfiles":[{"Method":"other"}]}),
            json!({"MaxStreamingBitrate":2_147_483_648_i64}),
            json!({"Id":"invalid"}),
        ] {
            assert!(
                serde_json::from_value::<DeviceProfile>(invalid.clone()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn mpegts_mode_uses_the_openapi_spelling_on_output() {
        for key in ["EnableMpegtsM2TsMode", "enableMpegtsM2TsMode"] {
            let output = canonical(json!({"TranscodingProfiles":[{(key):true}]}));
            assert_eq!(
                output["TranscodingProfiles"][0]["EnableMpegtsM2TsMode"], true,
                "{key}"
            );
        }
    }

    #[test]
    fn profiles_and_conditions_must_be_objects() {
        for invalid in [
            json!({"DirectPlayProfiles":[[]]}),
            json!({"TranscodingProfiles":[["mp4"]]}),
            json!({"ContainerProfiles":[[]]}),
            json!({"CodecProfiles":[[]]}),
            json!({"SubtitleProfiles":[[]]}),
            json!({"TranscodingProfiles":[{"Conditions":[[]]}]}),
            json!({"ContainerProfiles":[{"Conditions":[[]]}]}),
            json!({"CodecProfiles":[{"Conditions":[[]]}]}),
            json!({"CodecProfiles":[{"ApplyConditions":[[]]}]}),
        ] {
            assert!(
                serde_json::from_value::<DeviceProfile>(invalid.clone()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn optional_profile_accepts_only_null_or_an_object() {
        assert!(optional_profile(json!(null)).unwrap().is_none());
        let profile = optional_profile(json!({"name":"Example"}))
            .unwrap()
            .unwrap();
        assert_eq!(serde_json::to_value(profile).unwrap()["Name"], "Example");
        assert!(optional_profile(json!([])).is_err());
        assert!(optional_profile(json!(["Example"])).is_err());
    }

    // Local GMS bound on the number of entries expanded with profile defaults.
    #[test]
    fn list_limit_applies_to_profiles_and_nested_conditions() {
        for count in [256, 257] {
            let entries = vec![json!({}); count];
            for input in [
                json!({"SubtitleProfiles":entries}),
                json!({"CodecProfiles":[{"ApplyConditions":entries}]}),
            ] {
                assert_eq!(
                    serde_json::from_value::<DeviceProfile>(input).is_ok(),
                    count == 256,
                    "list of {count} entries"
                );
            }
        }
    }
}
