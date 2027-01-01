// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unchanged video and selected original subtitle files, including cue times.

use super::*;

#[path = "../../../../crates/gms-media/src/subtitle/ass/example.rs"]
mod ass;
#[path = "../../../../crates/gms-media/src/subtitle/pgs/example.rs"]
mod pgs;

const DE: &[u8] =
    b"1\n00:00:00,250 --> 00:00:00,750\nEins\n\n2\n00:00:01,000 --> 00:00:01,750\nZwei\n\n";
const EN: &[u8] = b"WEBVTT\n\n00:00.250 --> 00:00.750\nOne\n\n00:01.000 --> 00:01.750\nTwo\n\n";

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn compatible_subtitles_are_separate_and_the_video_is_unchanged(pool: PgPool) {
    let movie = Library::new(&pool, "mkv").await;
    let forced = pgs::example();
    let cases = [
        ("de.srt", "subrip", "de", false, DE),
        ("en.forced.vtt", "webvtt", "en", true, EN),
        ("fr.ass", "ass", "fr", false, ass::EXAMPLE.as_bytes()),
        (
            "ja.forced.sup",
            "hdmv_pgs_subtitle",
            "ja",
            true,
            forced.as_slice(),
        ),
    ];
    for (name, _, _, _, data) in cases {
        fs::write(movie.dir.path().join(format!("amber.{name}")), data).unwrap();
    }
    let initial = external_subtitles(&movie, "GET").await;
    assert_eq!(initial.len(), 4);
    for (_, codec, language, forced, expected) in cases {
        let selected = initial.iter().find(|t| t["Codec"] == codec).unwrap();
        let body = json!({
          "MediaSourceId":movie.source, "SubtitleStreamIndex":selected["Index"],
          "DeviceProfile":{
             "Name":"Local subtitle renderer",
             "DirectPlayProfiles":[{"Container":"mkv","Type":"Video","VideoCodec":"h264"}],
             "TranscodingProfiles":[],
             "SubtitleProfiles":[{"Format":codec,"Method":"External"}]
          }
        });
        let (status, _, data) = movie.read("POST", &movie.info(), None, Some(body)).await;
        assert_eq!(status, StatusCode::OK);
        let info: Value = serde_json::from_slice(&data).unwrap();
        let source = &info["MediaSources"][0];
        assert_eq!(source["SupportsDirectPlay"], true);
        assert!(source.get("TranscodingUrl").is_none());
        let track = source["MediaStreams"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["Index"] == selected["Index"])
            .unwrap();
        assert_eq!(track["Language"], language);
        assert_eq!(track["IsForced"], forced);
        assert_eq!(track["DeliveryMethod"], "External");
        let (status, _, data) = movie
            .read("GET", track["DeliveryUrl"].as_str().unwrap(), None, None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(data, expected);
        let (status, _, video) = movie.read("GET", &movie.url(".mkv"), None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            video == original("mkv"),
            "unexpected video change for {codec}"
        );
    }
}
