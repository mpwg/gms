// SPDX-License-Identifier: AGPL-3.0-or-later

//! #64. Jellyfin 12.4.0 PlaybackInfo fields, GMS worker and RFC 8216 §3.3.
//! The synthetic MKV has eight IDRs and two distinguishable AAC tracks.

use super::{Library, report, worker};
use axum::{Extension, http::StatusCode};
use gms_server::Hls;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

#[path = "hls/lifecycle.rs"]
mod lifecycle;

async fn setup(pool: &PgPool) -> (Library, worker::Running, Vec<u8>) {
    let bytes = worker::fixture();
    let mut movie = Library::import(pool, "Pulses", "Pulses.mkv", &bytes).await;
    let root = movie.dir.path().canonicalize().unwrap();
    let worker = worker::Running::start(&root);
    movie.app = movie.app.layer(Extension(Hls::new(root, worker.socket())));
    (movie, worker, bytes)
}

async fn get(movie: &Library, path: &str) -> Vec<u8> {
    let (status, _, bytes) = movie.read("GET", path, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!bytes.is_empty());
    bytes
}

struct Presentation {
    info: Value,
    playlist: String,
    init: String,
    segments: Vec<String>,
}

impl Presentation {
    async fn request(movie: &Library, seek: Option<&Self>) -> Value {
        Self::request_at(movie, seek, if seek.is_some() { 40_000_000 } else { 0 }).await
    }

    async fn request_at(movie: &Library, seek: Option<&Self>, ticks: u64) -> Value {
        let mut path = movie.info();
        if let Some(old) = seek {
            let id = old.info["PlaySessionId"].as_str().unwrap();
            path.push_str(&format!("?PlaySessionId={id}"));
        }
        let request = json!({
            "EnableDirectPlay":false, "EnableDirectStream":true, "EnableTranscoding":true,
            "AllowVideoStreamCopy":true, "AllowAudioStreamCopy":true,
            "MediaSourceId":movie.source.simple().to_string(), "AudioStreamIndex":2,
            "StartTimeTicks":ticks,
            "DeviceProfile":{"TranscodingProfiles":[{
                "Type":"Video","Context":"Streaming","Protocol":"hls",
                "Container":"mp4","VideoCodec":"h264","AudioCodec":"aac"
            }]}
        });
        let (status, _, bytes) = movie.read("POST", &path, None, Some(request)).await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn open(movie: &Library, seek: Option<&Self>) -> Self {
        let info = Self::request(movie, seek).await;
        let source = &info["MediaSources"][0];
        assert_eq!(source["DefaultAudioStreamIndex"], 2);
        let playlist = source["TranscodingUrl"]
            .as_str()
            .expect("missing HLS URL")
            .to_owned();
        assert_eq!(source["Id"], movie.source.simple().to_string());
        assert!(playlist.starts_with('/') && !playlist.starts_with("//"));
        assert!(!playlist.contains(['?', '#']));
        if let Some(old) = seek {
            assert_eq!(old.info["PlaySessionId"], info["PlaySessionId"]);
            assert_ne!(old.playlist, playlist);
        }
        let base = playlist.rsplit_once('/').unwrap().0;
        let text = String::from_utf8(get(movie, &playlist).await).unwrap();
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("#EXTM3U"));
        let map = lines
            .find_map(|s| s.strip_prefix("#EXT-X-MAP:URI="))
            .unwrap();
        assert_eq!(map, r#""init.mp4""#);
        let init = format!("{base}/{}", map.trim_matches('"'));
        let mut segments = Vec::new();
        for i in 0..if seek.is_some() { 1 } else { 2 } {
            assert_eq!(lines.next(), Some("#EXTINF:4.000000000,"));
            let relative = lines.next().unwrap();
            assert_eq!(relative, format!("segments/{i}.m4s"));
            segments.push(format!("{base}/{relative}"));
        }
        assert_eq!(lines.next(), Some("#EXT-X-ENDLIST"));
        assert!(lines.next().is_none());
        Self {
            info,
            playlist,
            init,
            segments,
        }
    }

    async fn denied(&self, movie: &Library) {
        for path in [&self.playlist, &self.init, &self.segments[0]] {
            let (status, _, bytes) = movie.read("GET", path, None, None).await;
            assert!(status.is_client_error(), "unexpected HLS status {status}");
            assert!(bytes.is_empty());
        }
    }
}

fn word(data: &[u8]) -> usize {
    u32::from_be_bytes(data[..4].try_into().unwrap()) as usize
}

fn take<'a>(input: &mut &'a [u8], tag: &[u8; 4]) -> &'a [u8] {
    assert_eq!(&input[4..8], tag);
    &input.split_off(..word(input)).unwrap()[8..]
}

// Resolve trun offsets independently. The selected track has a pulse at
// 1 s followed by raw AAC silence with gain 101, distinct from track 2.
fn check_fragment(data: &[u8], source: &[u8], video_ms: u64, audio_ms: u64, packets: usize) {
    check_samples(data, source, video_ms, audio_ms, 4, packets)
}

fn check_samples(
    data: &[u8],
    source: &[u8],
    video_ms: u64,
    audio_ms: u64,
    frames: usize,
    packets: usize,
) {
    let mut stream = data;
    take(&mut stream, b"styp");
    let base = stream.len();
    let mut moof = take(&mut stream, b"moof");
    take(&mut moof, b"mfhd");
    let mut payload = take(&mut stream, b"mdat");
    assert!(stream.is_empty());
    for (id, time, count, duration) in [
        (1, video_ms * 90, frames, 90_000),
        (2, audio_ms * 32, packets, 1024),
    ] {
        let mut track = take(&mut moof, b"traf");
        assert_eq!(word(&take(&mut track, b"tfhd")[4..]), id);
        let decode = take(&mut track, b"tfdt");
        assert_eq!(decode[0], 1);
        assert_eq!(decode[4..], time.to_be_bytes());
        let run = take(&mut track, b"trun");
        assert_eq!(word(run), 0x701);
        assert_eq!(word(&run[4..]), count);
        assert_eq!(word(&run[8..]), base - payload.len());
        assert_eq!(run.len(), 12 + count * 12);
        for (i, row) in run[12..].as_chunks::<12>().0.iter().enumerate() {
            assert_eq!(word(row), duration);
            let packet = payload.split_off(..word(&row[4..])).unwrap();
            if id == 1 {
                assert_eq!(packet[4], 0x65);
                assert!(source.windows(packet.len()).any(|bytes| bytes == packet));
            } else if audio_ms == 1000 && i == 0 {
                assert_eq!(packet, [1, 0x48, 2, 4, 0x81, 0, 0x7c, 1, 0xc0]);
            } else {
                assert_eq!(packet, [0, 0xca, 0, 7]);
            }
        }
    }
    assert!(moof.is_empty() && payload.is_empty());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn relative_playlist_serves_the_selected_late_audio_and_original_video(pool: PgPool) {
    let (movie, _worker, source) = setup(&pool).await;
    let play = Presentation::open(&movie, None).await;
    let init = get(&movie, &play.init).await;
    let mut boxes = init.as_slice();
    take(&mut boxes, b"ftyp");
    let movie_box = take(&mut boxes, b"moov");
    assert!(movie_box.windows(4).any(|tag| tag == b"avcC"));
    assert!(movie_box.windows(4).any(|tag| tag == b"esds"));
    assert!(boxes.is_empty());
    check_fragment(&get(&movie, &play.segments[0]).await, &source, 0, 1000, 94);
    check_fragment(
        &get(&movie, &play.segments[1]).await,
        &source,
        4000,
        4008,
        124,
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn seek_invalidates_only_the_requesting_devices_previous_generation(pool: PgPool) {
    let (mut movie, _worker, source) = setup(&pool).await;
    let old = Presentation::open(&movie, None).await;
    report(&movie, movie.item, &old.info, "/Sessions/Playing", 0).await;
    let television = Library::login(&pool, "Lee", "television").await;
    let tablet = std::mem::replace(&mut movie.login, television);
    let other = Presentation::open(&movie, None).await;
    report(&movie, movie.item, &other.info, "/Sessions/Playing", 0).await;
    assert_ne!(other.info["PlaySessionId"], old.info["PlaySessionId"]);
    assert_ne!(other.playlist, old.playlist);
    let original = get(&movie, &other.segments[0]).await;

    let television = std::mem::replace(&mut movie.login, tablet);
    let sought = Presentation::open(&movie, Some(&old)).await;
    old.denied(&movie).await;
    // At 4 s the packet that began at 3.976 s still covers the seek point.
    check_fragment(
        &get(&movie, &sought.segments[0]).await,
        &source,
        4000,
        3976,
        125,
    );
    movie.login = television;
    get(&movie, &other.playlist).await;
    assert!(get(&movie, &other.segments[0]).await == original);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn known_urls_require_the_owning_device_and_an_active_playback_slot(pool: PgPool) {
    let (mut movie, _worker, _) = setup(&pool).await;
    let play = Presentation::open(&movie, None).await;
    report(&movie, movie.item, &play.info, "/Sessions/Playing", 0).await;
    get(&movie, &play.init).await;
    let first = get(&movie, &play.segments[0]).await;
    let television = Library::login(&pool, "Lee", "television").await;
    let tablet = std::mem::replace(&mut movie.login, television);
    play.denied(&movie).await;
    movie.login = tablet;
    assert!(get(&movie, &play.segments[0]).await == first);
    report(
        &movie,
        movie.item,
        &play.info,
        "/Sessions/Playing/Stopped",
        10_000_000,
    )
    .await;
    play.denied(&movie).await;

    let next = Presentation::open(&movie, None).await;
    report(&movie, movie.item, &next.info, "/Sessions/Playing", 0).await;
    assert!(get(&movie, &next.segments[0]).await == first);
    let id: Uuid = next.info["PlaySessionId"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let aged = sqlx::query(
        "UPDATE playback_slots SET expires_at=clock_timestamp()-interval '1 second'
                            WHERE play_session_id=$1 AND expires_at IS NOT NULL",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(aged.rows_affected(), 1);
    next.denied(&movie).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn worker_crash_interrupts_hls_but_not_direct_play(pool: PgPool) {
    let (movie, worker, source) = setup(&pool).await;
    let play = Presentation::open(&movie, None).await;
    get(&movie, &play.segments[0]).await;
    drop(worker);
    let (status, _, bytes) = movie.read("GET", &play.segments[1], None, None).await;
    assert!(status.is_server_error(), "unexpected HLS status {status}");
    assert!(bytes.is_empty());
    assert!(get(&movie, &movie.url(".mkv")).await == source);
}

async fn slots(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM playback_slots WHERE expires_at IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn out_of_order_or_unlisted_requests_do_not_start_or_renew_a_slot(pool: PgPool) {
    let (movie, _worker, _) = setup(&pool).await;
    let info = Presentation::request(&movie, None).await;
    let url = info["MediaSources"][0]["TranscodingUrl"].as_str().unwrap();
    let base = url.rsplit_once('/').unwrap().0;
    for name in ["init.mp4", "segments/0.m4s", "segments/1000.m4s"] {
        let path = format!("{base}/{name}");
        let (status, _, data) = movie.read("GET", &path, None, None).await;
        assert!(status.is_client_error() && data.is_empty());
        assert_eq!(slots(&pool).await, 0);
    }
    get(&movie, url).await;
    assert_eq!(slots(&pool).await, 1);
    let read_generation = || {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT generation FROM playback_slots WHERE expires_at IS NOT NULL",
        )
        .fetch_one(&pool)
    };
    let before = read_generation().await.unwrap();
    let (status, _, data) = movie
        .read("GET", &format!("{base}/segments/2.m4s"), None, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(data.is_empty());
    assert_eq!(read_generation().await.unwrap(), before);
    get(&movie, &format!("{base}/segments/1.m4s")).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn missing_media_during_hls_releases_the_slot_on_worker_failure(pool: PgPool) {
    let (movie, _worker, _) = setup(&pool).await;
    let play = Presentation::open(&movie, None).await;
    assert_eq!(slots(&pool).await, 1);
    std::fs::remove_file(movie.dir.path().join("Pulses.mkv")).unwrap();
    let (status, _, data) = movie.read("GET", &play.segments[0], None, None).await;
    assert!(status.is_client_error() && data.is_empty());
    assert_eq!(slots(&pool).await, 0);
    play.denied(&movie).await;
}

async fn pass_time(seconds: u64) {
    // Advance the server's idle deadline without sleeping or advancing the
    // external database and worker clocks. Resume before any network I/O.
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(seconds)).await;
    tokio::time::resume();
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_valid_ping_keeps_a_paused_presentation_available(pool: PgPool) {
    let (movie, _worker, _) = setup(&pool).await;
    let play = Presentation::open(&movie, None).await;
    report(&movie, movie.item, &play.info, "/Sessions/Playing", 0).await;
    pass_time(60).await;
    let path = format!(
        "/Sessions/Playing/Ping?PlaySessionId={}",
        play.info["PlaySessionId"].as_str().unwrap()
    );
    assert_eq!(
        movie.read("POST", &path, None, None).await.0,
        StatusCode::NO_CONTENT
    );
    pass_time(40).await;
    get(&movie, &play.segments[1]).await;
    pass_time(91).await;
    play.denied(&movie).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn user_policy_cannot_override_the_server_video_ceiling(pool: PgPool) {
    use gms_store::server_settings;
    use std::{io::ErrorKind, os::unix::net::UnixListener};

    let mut movie = Library::new(&pool, "mp4").await;
    let root = movie.dir.path().canonicalize().unwrap();
    let socket = root.join("probe.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    movie.app = movie.app.layer(Extension(Hls::new(root, socket)));
    server_settings::set_video(&pool, movie.admin, false)
        .await
        .unwrap();
    let admin = Library::login(&pool, "Robin", "console").await;
    let regular = std::mem::replace(&mut movie.login, admin);
    let path = format!("/Users/{}/Policy", movie.user);
    let (status, _, bytes) = movie
        .read(
            "POST",
            &path,
            None,
            Some(json!({
                "EnableVideoPlaybackTranscoding":true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(bytes.is_empty());
    movie.login = regular;
    let profile = movie.get_json("/Users/Me").await;
    assert_eq!(profile["Policy"]["EnableVideoPlaybackTranscoding"], true);
    assert!(
        !server_settings::load(&pool, movie.admin)
            .await
            .unwrap()
            .allow_video_transcoding
    );

    // Mirror the forced HLS request for the generated AVC movie in Jellyfin
    // 12.4.0. No video copy, Direct Play or Direct Stream can satisfy it.
    let request = json!({
        "EnableDirectPlay":false, "EnableDirectStream":false,"EnableTranscoding":true,
        "AllowVideoStreamCopy":false,"AllowAudioStreamCopy":true,
        "DeviceProfile":{"Name":"GMS test", "MaxStreamingBitrate":1000000, "DirectPlayProfiles":[],
            "TranscodingProfiles":[{"Type":"Video","Context":"Streaming","Protocol":"hls",
                "Container":"mp4","VideoCodec":"h264","AudioCodec":"aac"}]}
    });
    let (status, _, reply) = movie.read("POST", &movie.info(), None, Some(request)).await;
    assert_eq!(status, StatusCode::OK);
    let info: Value = serde_json::from_slice(&reply).unwrap();
    assert_eq!(
        info,
        json!({"MediaSources":[],"ErrorCode":"NoCompatibleStream"})
    );
    assert_eq!(slots(&pool).await, 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM playback_sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn second_half_seek_keeps_one_slot_and_includes_the_packet_crossing_the_keyframe(
    pool: PgPool,
) {
    let (movie, _worker, source) = setup(&pool).await;
    let old = Presentation::open(&movie, None).await;
    report(&movie, movie.item, &old.info, "/Sessions/Playing", 0).await;
    assert_eq!(slots(&pool).await, 1);

    // #92 T2. At 6.5 s of 8 s, seek to the 6 s IDR. Two samples remain.
    let next = Presentation::request_at(&movie, Some(&old), 65_000_000).await;
    assert_eq!(next["PlaySessionId"], old.info["PlaySessionId"]);
    let playlist = next["MediaSources"][0]["TranscodingUrl"].as_str().unwrap();
    let base = playlist.rsplit_once('/').unwrap().0;
    let text = String::from_utf8(get(&movie, playlist).await).unwrap();
    let spans = text
        .lines()
        .filter(|s| s.starts_with("#EXTINF:"))
        .collect::<Vec<_>>();
    assert_eq!(spans, ["#EXTINF:2.000000000,"]);
    let paths = text
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(paths, ["segments/0.m4s"]);
    let bytes = get(&movie, &format!("{base}/{}", paths[0])).await;
    // The second audio track starts at 1 s. Packet 156 spans 5.992–6.024 s.
    check_samples(&bytes, &source, 6000, 5992, 2, 62);
    old.denied(&movie).await;
    assert_eq!(slots(&pool).await, 1);
    report(
        &movie,
        movie.item,
        &next,
        "/Sessions/Playing/Stopped",
        65_000_000,
    )
    .await;
    assert_eq!(slots(&pool).await, 0);
}
