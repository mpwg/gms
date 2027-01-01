// SPDX-License-Identifier: AGPL-3.0-or-later

//! #54. Synthetic Matroska v4 subtitle tracks and Jellyfin 12.4.0
//! PlaybackInfo and subtitle stream contracts.

use super::*;

#[expect(
    clippy::duplicate_mod,
    reason = "The embedded subtitle fixture uses one synthetic H.264 frame"
)]
#[path = "../../../../xtask/src/bin/fixtures/h264.rs"]
mod h264;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
const FRAMES: u32 = 1;
const INTERVAL_MS: u32 = 1_000;

// RFC 8794 §§4–7, RFC 9559 §§5, 10–11. All sizes use four-byte VINTs.
fn element(id: u32, payload: impl AsRef<[u8]>) -> Vec<u8> {
    let payload = payload.as_ref();
    let tag = id.to_be_bytes();
    let size = (0x1000_0000 | payload.len() as u32).to_be_bytes();
    [&tag[id.leading_zeros() as usize / 8..], &size, payload].concat()
}

fn track(number: u8, codec: &str, language: &str, default: bool, forced: bool) -> Vec<u8> {
    let mut entry = [
        element(0xd7, [number]),
        element(0x73c5, [number]),
        element(0x83, [if number == 1 { 1 } else { 17 }]),
        element(0x86, codec),
        element(0x22b59d, language),
        element(0x88, [u8::from(default)]),
        element(0x55aa, [u8::from(forced)]),
    ]
    .concat();
    if number == 1 {
        entry.extend(element(0x63a2, h264::configuration()));
        entry.extend(element(0x23e383, (INTERVAL_MS * 1_000_000).to_be_bytes()));
        entry.extend(element(
            0xe0,
            [
                element(0xb0, WIDTH.to_be_bytes()),
                element(0xba, HEIGHT.to_be_bytes()),
            ]
            .concat(),
        ));
    } else if codec == "S_TEXT/ASS" {
        entry.extend(element(
            0x63a2,
            "[Script Info]\nScriptType: v4.00+\n\n[Events]\n",
        ));
    }
    element(0xae, entry)
}

fn caption(number: u8, data: &[u8]) -> Vec<u8> {
    let block = [&[0x80 | number, 0, 0, 0][..], data].concat();
    element(
        0xa0,
        [element(0xa1, block), element(0x9b, 1_000_u16.to_be_bytes())].concat(),
    )
}

// A 2x2 white bitmap at (8, 8), with one palette entry and two RLE lines.
// https://blog.thescorpius.com/index.php/2017/07/15/presentation-graphic-stream-sup-files-bluray-subtitle-format/
const PGS: &[&[u8]] = &[
    &[
        0x16, 0, 19, 0x07, 0x80, 0x04, 0x38, 0x10, 0, 0, 0x80, 0, 0, 1, 0, 0, 0, 0, 0, 8, 0, 8,
    ],
    &[0x17, 0, 10, 1, 0, 0, 8, 0, 8, 0, 2, 0, 2],
    &[0x14, 0, 7, 0, 0, 1, 235, 128, 128, 255],
    &[
        0x15, 0, 19, 0, 0, 0, 0xc0, 0, 0, 12, 0, 2, 0, 2, 1, 1, 0, 0, 1, 1, 0, 0,
    ],
    &[0x80, 0, 0],
];

// https://www.matroska.org/technical/subtitles.html
// Sparse TrackNumbers distinguish Matroska identities from Jellyfin indices.
fn movie_bytes() -> Vec<u8> {
    let header = element(
        0x1a45dfa3,
        [
            element(0x4282, "matroska"),
            element(0x4287, [4]),
            element(0x4285, [2]),
        ]
        .concat(),
    );
    let info = element(
        0x1549a966,
        [
            element(0x4489, f64::from(INTERVAL_MS).to_be_bytes()),
            element(0x4d80, "GMS"),
            element(0x5741, "GMS"),
        ]
        .concat(),
    );
    let tracks = element(
        0x1654ae6b,
        [
            track(1, "V_MPEG4/ISO/AVC", "und", true, false),
            track(3, "S_TEXT/UTF8", "de", false, true),
            track(7, "S_TEXT/ASS", "en", true, false),
            track(8, "S_TEXT/WEBVTT", "fr", false, false),
            track(12, "S_HDMV/PGS", "ja", false, false),
        ]
        .concat(),
    );
    let video = h264::frames(84, 169, 100).next().unwrap();
    let cluster = element(
        0x1f43b675,
        [
            element(0xe7, [0]),
            element(0xa3, [vec![0x81, 0, 0, 0x80], video].concat()),
            caption(3, b"Ausgang"),
            caption(7, b"0,0,Default,,0,0,0,,[Birds chirp]"),
            caption(8, b"Bonjour"),
            element(0xa3, [vec![0x8c, 1, 0xf4, 0x80], PGS.concat()].concat()),
        ]
        .concat(),
    );
    [
        header,
        element(0x18538067, [info, tracks, cluster].concat()),
    ]
    .concat()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn embedded_tracks_and_a_same_language_sidecar_have_distinct_delivery_urls(pool: PgPool) {
    let movie = Library::import(&pool, "Sky", "sky.mkv", &movie_bytes()).await;
    fs::write(movie.dir.path().join("sky.de.srt"), SRT).unwrap();
    let info = movie.get_json(&movie.info()).await;
    let tracks = info["MediaSources"][0]["MediaStreams"].as_array().unwrap();
    assert_eq!(tracks.len(), 6);
    let mut indices = std::collections::BTreeSet::new();
    for track in tracks {
        assert!(indices.insert(track["Index"].as_u64().unwrap()));
    }
    // At 500 ms every SUP segment has PTS 45,000 (90 kHz) and zero DTS.
    let mut sup = Vec::new();
    for segment in PGS {
        sup.extend_from_slice(b"PG\0\0\xaf\xc8\0\0\0\0");
        sup.extend_from_slice(segment);
    }
    let mut urls = Vec::new();
    for (codec, ext, language, external, default, forced, expected) in [
        (
            "subrip",
            "srt",
            "de",
            false,
            false,
            true,
            &b"1\n00:00:00,000 --> 00:00:01,000\nAusgang\n\n"[..],
        ),
        ("ass", "ass", "en", false, true, false, ASS),
        (
            "webvtt",
            "vtt",
            "fr",
            false,
            false,
            false,
            b"WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nBonjour\n\n",
        ),
        (
            "hdmv_pgs_subtitle",
            "sup",
            "ja",
            false,
            false,
            false,
            sup.as_slice(),
        ),
        ("subrip", "srt", "de", true, false, false, SRT),
    ] {
        let track = tracks
            .iter()
            .find(|t| t["Type"] == "Subtitle" && t["Codec"] == codec && t["IsExternal"] == external)
            .unwrap();
        let index = track["Index"].as_u64().unwrap();
        let url = format!(
            "/Videos/{}/{}/Subtitles/{index}/Stream.{ext}",
            movie.item.simple(),
            movie.source.simple()
        );
        assert_eq!(track["DeliveryUrl"], url, "{codec}");
        assert_eq!(track["Language"], language);
        assert_eq!(track["IsDefault"], default);
        assert_eq!(track["IsForced"], forced);
        assert_eq!(track["SupportsExternalStream"], true);
        assert_eq!(track["IsTextSubtitleStream"], ext != "sup");
        assert!(!urls.contains(&url));
        let (status, _, body) = movie.read("GET", &url, None, None).await;
        assert_eq!(status, StatusCode::OK, "{codec}");
        assert_eq!(body, expected, "{codec}");
        urls.push(url);
    }
    accounts::set_grant(&pool, movie.admin, movie.user, movie.library, false)
        .await
        .unwrap();
    for url in urls {
        missing_subtitle(&movie, &url).await;
    }
}
