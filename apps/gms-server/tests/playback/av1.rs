// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unchanged 4K Matroska delivery and WebVTT cue timing for #75.

use super::*;

#[path = "../../../../crates/gms-media/tests/av1_mkv/mod.rs"]
mod av1_mkv;

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn av1_opus_and_forced_webvtt_share_the_original_timeline(pool: PgPool) {
    check_delivery(&pool, av1_mkv::movie(), 1).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn av1_stereo_opus_and_forced_webvtt_keep_the_original_bytes(pool: PgPool) {
    check_delivery(&pool, av1_mkv::stereo_movie(), 2).await;
}

async fn check_delivery(pool: &PgPool, source: Vec<u8>, channels: u32) {
    let movie = Library::import(pool, "Panels", "panels.mkv", &source).await;
    let profile = json!({
        "MediaSourceId":movie.source,
        "DeviceProfile":{
            "Name":"Local 4K",
            "DirectPlayProfiles":[{"Type":"Video","Container":"mkv","VideoCodec":"av1","AudioCodec":"opus"}],
            "SubtitleProfiles":[{"Format":"webvtt","Method":"External"}]
        }
    });
    let (status, _, data) = movie.read("POST", &movie.info(), None, Some(profile)).await;
    assert_eq!(status, StatusCode::OK);
    let response: Value = serde_json::from_slice(&data).unwrap();
    let info = &response["MediaSources"][0];
    assert_eq!(info["SupportsDirectPlay"], true);
    assert!(info.get("TranscodingUrl").is_none());
    assert_eq!(info["RunTimeTicks"], 1_200_000);
    let tracks = info["MediaStreams"].as_array().unwrap();
    assert_eq!(tracks.len(), 3);
    assert_eq!(tracks[0]["Codec"], "av1");
    assert_eq!(tracks[0]["Width"], 3840);
    assert_eq!(tracks[0]["Height"], 2160);
    assert_eq!(tracks[1]["Codec"], "opus");
    assert_eq!(tracks[1]["SampleRate"], 48_000);
    assert_eq!(tracks[1]["Channels"], channels);
    let caption = &tracks[2];
    assert_eq!(caption["Codec"], "webvtt");
    assert_eq!(caption["IsForced"], true);
    assert_eq!(caption["Language"], "eng");
    let (status, _, webvtt) = movie
        .read("GET", caption["DeliveryUrl"].as_str().unwrap(), None, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        webvtt,
        b"WEBVTT\n\n00:00:00.040 --> 00:00:00.080\nMarker\n\n"
    );
    let (status, _, bytes) = movie.read("GET", &movie.url(".mkv"), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, source);
}
