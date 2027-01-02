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

// #94. The French sibling file and the two-second cue window are from
// the Jellyfin 12.4.0 playback comparison. Keep the two languages distinct.
const MARKERS: &[u8] =
    b"1\n00:00:02,000 --> 00:00:03,000\nAurora\n\n2\n00:00:12,000 --> 00:00:13,000\nTwilight\n\n";

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn episode_windows_select_the_requested_track_and_shift_only_webvtt(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    let (dir, episode, file) = add_episode(&pool, &c, &long_episode::build()).await;
    let french = dir.path().join("Wave - S01E01.fr.srt");
    fs::write(&french, MARKERS).unwrap();
    fs::write(dir.path().join("Wave - S01E01.de.srt"), DE).unwrap();
    let info = c
        .get_json(&format!("/Items/{}/PlaybackInfo", episode.simple()))
        .await;
    let streams = info["MediaSources"][0]["MediaStreams"].as_array().unwrap();
    let index = |lang: &str| {
        streams
            .iter()
            .find(|row| row["Language"] == lang && row["IsExternal"] == true)
            .unwrap()["Index"]
            .as_i64()
            .unwrap()
    };
    let base = format!("/Videos/{}/{}/Subtitles", episode.simple(), file.simple());
    let fr = format!("{base}/{}", index("fr"));
    let de = format!("{base}/{}", index("de"));
    for (url, expected) in [
        (format!("{fr}/Stream.srt"), MARKERS),
        (format!("{de}/Stream.srt"), DE),
        (format!("{fr}/20000000/Stream.srt"), MARKERS),
        (
            format!("{fr}/50000000/Stream.srt?copyTimestamps=true"),
            MARKERS,
        ),
    ] {
        let (status, headers, bytes) = c.read("GET", &url, None, None).await;
        assert_eq!(status, StatusCode::OK, "{url}");
        assert_eq!(headers[header::CONTENT_TYPE], "application/x-subrip");
        assert_eq!(bytes, expected);
    }
    missing_subtitle(&c, &format!("{base}/99/Stream.srt")).await;
    let shifted = "WEBVTT\n\n00:00:07.000 --> 00:00:08.000\nTwilight";
    for (suffix, expected) in [
        (
            "Stream.vtt",
            "WEBVTT\n\n00:00:02.000 --> 00:00:03.000\nAurora\n\n00:00:12.000 --> 00:00:13.000\nTwilight",
        ),
        ("50000000/Stream.vtt", shifted),
        ("stream.vtt?StartPositionTicks=50000000", shifted),
        ("20000000/Stream.vtt?startPositionTicks=50000000", shifted),
        ("Stream.srt?format=vtt&StartPositionTicks=50000000", shifted),
        (
            "50000000/Stream.vtt?copyTimestamps=true",
            "WEBVTT\n\n00:00:12.000 --> 00:00:13.000\nTwilight",
        ),
        (
            "25000000/Stream.vtt?endPositionTicks=125000000",
            "WEBVTT\n\n00:00:00.000 --> 00:00:00.500\nAurora\n\n00:00:09.500 --> 00:00:10.500\nTwilight",
        ),
        (
            "Stream.vtt?EndPositionTicks=25000000&AddVttTimeMap=true",
            "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000\n\n00:00:02.000 --> 00:00:03.000\nAurora",
        ),
        ("160000000/Stream.vtt", "WEBVTT"),
    ] {
        let url = format!("{fr}/{suffix}");
        for method in ["GET", "HEAD"] {
            let (status, headers, bytes) = c.read(method, &url, None, None).await;
            assert_eq!(status, StatusCode::OK, "{url}");
            assert_eq!(headers[header::CONTENT_TYPE], "text/vtt");
            assert_eq!(headers[header::CONTENT_LENGTH], expected.len().to_string());
            assert_eq!(
                bytes,
                if method == "GET" {
                    expected.as_bytes()
                } else {
                    &[]
                }
            );
        }
    }
    let override_url = format!(
        "{de}/Stream.srt?index={}&format=vtt&startPositionTicks=50000000",
        index("fr")
    );
    assert_eq!(
        c.read("GET", &override_url, None, None).await.2,
        shifted.as_bytes()
    );
    fs::write(
        &french,
        str::from_utf8(MARKERS).unwrap().replace("Twilight", "Dusk"),
    )
    .unwrap();
    let bytes = c.read("GET", &override_url, None, None).await.2;
    assert_eq!(bytes, shifted.replace("Twilight", "Dusk").as_bytes());
    assert_eq!(
        c.read("GET", &format!("{de}/Stream.srt"), None, None)
            .await
            .2,
        DE
    );

    for (bad, key) in [
        ("wrong/Stream.vtt", "routeStartPositionTicks"),
        ("Stream.vtt?startPositionTicks=-1", "startPositionTicks"),
        (
            "Stream.vtt?StartPositionTicks=1&startPositionTicks=2",
            "startPositionTicks",
        ),
        ("Stream.vtt?endPositionTicks=wrong", "endPositionTicks"),
        ("Stream.vtt?copyTimestamps=abc", "copyTimestamps"),
    ] {
        let (status, _, bytes) = c.read("GET", &format!("{fr}/{bad}"), None, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(problem["errors"][key].is_array(), "{problem}");
    }
    for bad in [
        format!("{fr}/Stream.vtt?mediaSourceId={}", c.source),
        format!("{fr}/Stream.vtt?itemId={}", c.item),
        format!("{fr}/Stream.vtt?index=99"),
    ] {
        missing_subtitle(&c, &bad).await;
    }
}

// #94. The VOD playlist uses the selected source's duration. Segment
// requests carry the same authorized header as the playlist request.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn subtitle_playlist_and_each_segment_require_current_access(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    fs::write(c.dir.path().join("amber.de.srt"), DE).unwrap();
    let track = &external_subtitles(&c, "GET").await[0];
    let (parent, _) = track["DeliveryUrl"]
        .as_str()
        .unwrap()
        .rsplit_once('/')
        .unwrap();
    let path = format!("{parent}/subtitles.m3u8");
    let list = format!("{path}?segmentLength=1");
    let (status, headers, bytes) = c.read("GET", &list, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "application/vnd.apple.mpegurl"
    );
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
    let playlist = str::from_utf8(&bytes).unwrap();
    assert_eq!(
        playlist,
        concat!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-VERSION:3\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n",
            "#EXTINF:1,\nstream.vtt?CopyTimestamps=true&AddVttTimeMap=true&StartPositionTicks=0&EndPositionTicks=10000000\n",
            "#EXTINF:1,\nstream.vtt?CopyTimestamps=true&AddVttTimeMap=true&StartPositionTicks=10000000&EndPositionTicks=20000000\n",
            "#EXT-X-ENDLIST\n"
        )
    );
    let urls: Vec<_> = playlist
        .lines()
        .filter(|s| !s.starts_with('#'))
        .map(|s| format!("{parent}/{s}"))
        .collect();
    for (i, url) in urls.iter().enumerate() {
        let (status, headers, bytes) = c.read("GET", url, None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "text/vtt");
        let s = str::from_utf8(&bytes).unwrap();
        assert!(s.starts_with("WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000\n\n"));
        assert_eq!(s.contains("Eins"), i == 0);
        assert!(s.contains("00:00:01.000 --> 00:00:01.750\nZwei"));
    }
    for value in [
        "",
        "?segmentLength=0",
        "?segmentLength=-1",
        "?SegmentLength=x",
        "?SegmentLength=1&segmentLength=3",
    ] {
        let (status, _, bytes) = c.read("GET", &format!("{path}{value}"), None, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(problem["errors"]["segmentLength"].is_array());
    }
    let missing = list.replace(&format!("/{}/subtitles", track["Index"]), "/99/subtitles");
    assert_ne!(list, missing);
    missing_subtitle(&c, &missing).await;
    accounts::set_grant(&pool, c.admin, c.user, c.library, false)
        .await
        .unwrap();
    for url in [&list, &urls[0], &urls[1]] {
        missing_subtitle(&c, url).await;
    }
}

// The map adds bytes to the first, otherwise valid, WebVTT segment.
// Reject the manifest rather than promising a segment that cannot fit.
#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn manifest_counts_the_timestamp_map_toward_the_segment_limit(pool: PgPool) {
    let c = Library::new(&pool, "mp4").await;
    let mut text = b"WEBVTT\n\n00:00:00.000 --> 00:00:01.000\n".to_vec();
    text.resize(8 * 1024 * 1024, b'x');
    fs::write(c.dir.path().join("amber.eng.vtt"), &text).unwrap();
    let track = &external_subtitles(&c, "GET").await[0];
    let (parent, _) = track["DeliveryUrl"]
        .as_str()
        .unwrap()
        .rsplit_once('/')
        .unwrap();
    let url = format!("{parent}/subtitles.m3u8?segmentLength=5");
    let (status, _, data) = c.read("GET", &url, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(data.is_empty());
}
