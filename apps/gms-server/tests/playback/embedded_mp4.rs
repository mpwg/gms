// SPDX-License-Identifier: AGPL-3.0-or-later

//! #54. Jellyfin 12.4.0 PlaybackInfo and GetSubtitle with synthetic
//! ISO/IEC 14496-30:2018 WebVTT and a separate subtitle in the same language.

use super::*;

fn atom(tag: &[u8; 4], bytes: &[u8]) -> Vec<u8> {
    let length = u32::try_from(bytes.len() + 8).unwrap();
    [&length.to_be_bytes()[..], tag, bytes].concat()
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|x| x.to_be_bytes()).collect()
}

fn movie(edited: bool) -> Vec<u8> {
    let mut file = clips::amber_mp4();
    let gap = atom(b"vtte", b"");
    let cue = atom(b"vttc", &atom(b"payl", b"Inside"));
    let entry = atom(
        b"wvtt",
        &[words(&[0, 1]), atom(b"vttC", b"WEBVTT\n\n")].concat(),
    );
    let table = atom(
        b"stbl",
        &[
            atom(b"stsd", &[words(&[0, 1]), entry].concat()),
            atom(b"stts", &words(&[0, 2, 1, 500, 1, 1500])),
            atom(b"stsc", &words(&[0, 1, 1, 2, 1])),
            atom(
                b"stsz",
                &words(&[0, 0, 2, gap.len() as u32, cue.len() as u32]),
            ),
            atom(b"stco", &words(&[0, 1, 0])),
        ]
        .concat(),
    );
    let reference = atom(
        b"dref",
        &[words(&[0, 1]), atom(b"url ", &words(&[1]))].concat(),
    );
    let info = [
        atom(b"nmhd", &words(&[0])),
        atom(b"dinf", &reference),
        table,
    ]
    .concat();
    let mut handler = words(&[0, 0]);
    handler.extend(b"text");
    handler.resize(25, 0);
    let media = atom(
        b"mdia",
        &[
            atom(b"mdhd", &words(&[0, 0, 0, 1000, 2000, 0x15c7_0000])), // eng
            atom(b"hdlr", &handler),
            atom(b"minf", &info),
        ]
        .concat(),
    );
    let mut header = words(&[3, 0, 0, 17, 0, 2000, 0, 0, 0, 0]);
    header.extend(words(&[1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30, 0, 0]));
    let mut track = atom(b"tkhd", &header);
    if edited {
        track.extend(atom(
            b"edts",
            &atom(
                b"elst",
                &words(&[0, 2, 500, u32::MAX, 1 << 16, 1500, 0, 1 << 16]),
            ),
        ));
    }
    track.extend(media);
    let mut track = atom(b"trak", &track);

    // Amber has one video chunk after moov. Extend moov with a second
    // track and put its two samples in a new mdat after the video.
    let moov = u32::from_be_bytes(file[..4].try_into().unwrap()) as usize;
    let length = u32::from_be_bytes(file[moov..moov + 4].try_into().unwrap()) as usize;
    let start = moov + length;
    let stco = file[..start].windows(4).position(|w| w == b"stco").unwrap();
    let size = track.len();
    file[moov..moov + 4].copy_from_slice(&((length + size) as u32).to_be_bytes());
    let next_id = moov + 8 + 8 + 96; // next_track_ID at the end of version 0 mvhd
    file[next_id..next_id + 4].copy_from_slice(&18_u32.to_be_bytes());
    file[stco + 12..stco + 16].copy_from_slice(&((start + size + 8) as u32).to_be_bytes());
    track[size - 4..].copy_from_slice(&((file.len() + size + 8) as u32).to_be_bytes());
    file.splice(start..start, track);
    file.extend(atom(b"mdat", &[gap, cue].concat()));
    file
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn same_language_webvtt_tracks_have_distinct_downloads(pool: PgPool) {
    let film = Library::import(&pool, "Amber", "amber.mp4", &movie(false)).await;
    fs::write(film.dir.path().join("amber.eng.default.forced.vtt"), VTT).unwrap();
    let info = film.get_json(&film.info()).await;
    let streams = info["MediaSources"][0]["MediaStreams"].as_array().unwrap();
    assert_eq!(streams.len(), 3);
    assert_eq!(streams[0]["Codec"], "h264");
    let embedded = b"WEBVTT\n\n00:00:00.500 --> 00:00:02.000\nInside\n\n";
    for (external, expected) in [(false, embedded.as_slice()), (true, VTT)] {
        let track = streams
            .iter()
            .find(|t| t["Type"] == "Subtitle" && t["IsExternal"] == external)
            .unwrap();
        assert_eq!(track["Language"], "eng");
        assert_eq!(track["Codec"], "webvtt");
        assert_eq!(track["SupportsExternalStream"], true);
        assert_eq!(track["IsTextSubtitleStream"], true);
        if external {
            assert_eq!(track["IsForced"], true);
            assert_eq!(track["IsDefault"], true);
        } else {
            assert_ne!(track["IsForced"], true);
            assert_ne!(track["IsDefault"], true);
        }
        let index = track["Index"].as_u64().unwrap();
        let base = format!(
            "/Videos/{}/{}/Subtitles/{index}/Stream",
            film.item.simple(),
            film.source.simple()
        );
        let url = track["DeliveryUrl"].as_str().unwrap();
        assert_eq!(url, format!("{base}.vtt"));
        for method in ["GET", "HEAD"] {
            let (status, headers, body) = film.read(method, url, None, None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(headers[header::CONTENT_LENGTH], expected.len().to_string());
            assert_eq!(headers[header::CONTENT_TYPE], "text/vtt; charset=utf-8");
            assert_eq!(body, if method == "GET" { expected } else { &[] });
        }
        missing_subtitle(&film, &format!("{base}.srt")).await;
    }
    assert_ne!(streams[1]["Index"], streams[2]["Index"]);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn edited_subtitle_track_has_no_download_with_unadjusted_timing(pool: PgPool) {
    let film = Library::import(&pool, "Amber", "amber.mp4", &movie(true)).await;
    let info = film.get_json(&film.info()).await;
    let track = &info["MediaSources"][0]["MediaStreams"][1];
    assert_eq!(track["Codec"], "webvtt");
    assert_eq!(track["IsExternal"], false);
    assert_ne!(track["SupportsExternalStream"], true);
    assert!(track["DeliveryUrl"].is_null());
    let index = track["Index"].as_u64().unwrap();
    let url = format!(
        "/Videos/{}/{}/Subtitles/{index}/Stream.vtt",
        film.item.simple(),
        film.source.simple()
    );
    missing_subtitle(&film, &url).await;
}
