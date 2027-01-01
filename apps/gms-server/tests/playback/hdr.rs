// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

#[path = "../../../../crates/gms-media/tests/av1_mp4/mod.rs"]
mod av1_mp4;
#[expect(
    dead_code,
    reason = "The HTTP test needs only the independent gray scenes"
)]
#[path = "../../../../crates/gms-media/tests/hevc_vectors/mod.rs"]
mod hevc_vectors;
#[path = "../../../../crates/gms-media/tests/hevc/mp4.rs"]
mod input;
#[expect(
    clippy::duplicate_mod,
    reason = "The same generator packages both AVC and HEVC fixtures"
)]
#[path = "../../../../xtask/src/bin/fixtures/single_track.rs"]
mod single_track;

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn hdr10plus_original_preserves_both_messages_and_their_pictures(pool: PgPool) {
    let source = input::movie();
    let bytes = original(&pool, &source, "hevc", 800_000).await;
    assert_eq!(
        bytes
            .windows(5)
            .filter(|w| *w == [0x4e, 1, 4, 49, 0xb5])
            .count(),
        2
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn hdr_av1_original_preserves_the_three_sync_samples(pool: PgPool) {
    let source = av1_mp4::movie(av1_mp4::RECORD);
    let bytes = original(&pool, &source, "av1", 1_200_000).await;
    assert!(bytes.ends_with(&av1_mp4::samples().concat()));
}

async fn original(pool: &PgPool, source: &[u8], codec: &str, duration: i64) -> Vec<u8> {
    let movie = Library::import(pool, "Levels", "levels.mp4", source).await;
    let profile = json!({
        "MediaSourceId":movie.source,
        "DeviceProfile":{"DirectPlayProfiles":[{"Type":"Video","Container":"mp4","VideoCodec":codec}]}
    });
    let (status, _, data) = movie.read("POST", &movie.info(), None, Some(profile)).await;
    assert_eq!(status, StatusCode::OK);
    let response: Value = serde_json::from_slice(&data).unwrap();
    let info = &response["MediaSources"][0];
    assert_eq!(info["SupportsDirectPlay"], true);
    assert_eq!(info["RunTimeTicks"], duration);
    let stream = &info["MediaStreams"][0];
    assert_eq!(stream["Codec"], codec);
    assert_eq!(stream["Width"], 3840);
    assert_eq!(stream["Height"], 2160);
    let (status, _, bytes) = movie.read("GET", &movie.url(".mp4"), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(bytes == source, "{codec} original differs");
    bytes
}
