// SPDX-License-Identifier: AGPL-3.0-or-later

//! HLS media playlists for fragmented MP4 (RFC 8216 §§3.3, 4.3 and 7).

use gms_types::jobs::{MAX_SEGMENTS, State, Status, VERSION};
use std::fmt::Write;

/// Render the complete VOD presentation. All URIs resolve relative to the
/// generation directory. The absolute start time stays in the fragments.
pub fn vod(status: &Status) -> Option<String> {
    const SECOND: u64 = 1_000_000_000;
    let durations = &status.durations_ns;
    if status.version != VERSION
        || status.state != State::Ready
        || durations.len() > MAX_SEGMENTS
        || status.completed as usize > durations.len()
        || durations.contains(&0)
    {
        return None;
    }
    durations
        .iter()
        .copied()
        .try_fold(status.first_ns, u64::checked_add)?;
    let target = durations.iter().max()?.div_ceil(SECOND);
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{target}\n\
         #EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n"
    );
    for (index, &ns) in durations.iter().enumerate() {
        writeln!(text, "#EXTINF:{}.{:09},", ns / SECOND, ns % SECOND).ok()?;
        writeln!(text, "segments/{index}.m4s").ok()?;
    }
    text.push_str("#EXT-X-ENDLIST\n");
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn ready() -> Status {
        Status {
            version: VERSION,
            id: Uuid::from_u128(123),
            state: State::Ready,
            completed: 0,
            first_ns: 7_000_000_000,
            durations_ns: vec![4_000_000_000, 4_400_000_000, 8_000_000],
        }
    }

    #[test]
    fn ready_advertises_the_whole_presentation_before_any_fragment_is_requested() {
        let mut status = ready();
        let text = vod(&status).unwrap();
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("#EXTM3U"));
        assert_eq!(lines.next(), Some("#EXT-X-VERSION:7"));
        assert_eq!(lines.next(), Some("#EXT-X-TARGETDURATION:5"));
        assert_eq!(lines.next(), Some("#EXT-X-MEDIA-SEQUENCE:0"));
        assert_eq!(lines.next(), Some("#EXT-X-PLAYLIST-TYPE:VOD"));
        assert_eq!(lines.next(), Some(r#"#EXT-X-MAP:URI="init.mp4""#));
        for (duration, path) in [
            ("4.000000000", "segments/0.m4s"),
            ("4.400000000", "segments/1.m4s"),
            ("0.008000000", "segments/2.m4s"),
        ] {
            let seconds = lines.next().unwrap().strip_prefix("#EXTINF:").unwrap();
            assert_eq!(seconds.strip_suffix(','), Some(duration));
            assert_eq!(lines.next(), Some(path));
        }
        assert_eq!(lines.next(), Some("#EXT-X-ENDLIST"));
        assert_eq!(lines.next(), None);
        assert!(text.ends_with('\n'));
        status.completed = 3;
        status.id = Uuid::from_u128(987);
        status.first_ns = 0;
        assert_eq!(vod(&status).as_deref(), Some(text.as_str()));
    }

    #[test]
    fn short_and_large_intervals_preserve_nanoseconds_without_rounding_overflow() {
        let mut status = ready();
        status.first_ns = u64::MAX - 1;
        status.durations_ns = vec![1];
        let text = vod(&status).unwrap();
        assert!(text.lines().any(|line| line == "#EXT-X-TARGETDURATION:1"));
        assert!(text.lines().any(|line| line == "#EXTINF:0.000000001,"));
        status.first_ns = 0;
        status.durations_ns = vec![u64::MAX];
        let text = vod(&status).unwrap();
        assert!(
            text.lines()
                .any(|line| line == "#EXT-X-TARGETDURATION:18446744074")
        );
        assert!(
            text.lines()
                .any(|line| line == "#EXTINF:18446744073.709551615,")
        );
    }

    #[test]
    fn rejects_incomplete_malformed_or_overflowing_timelines() {
        for state in [State::Indexing, State::Failed, State::Cancelled] {
            assert!(vod(&Status { state, ..ready() }).is_none());
        }
        assert!(
            vod(&Status {
                version: VERSION + 1,
                ..ready()
            })
            .is_none()
        );
        assert!(
            vod(&Status {
                completed: 4,
                ..ready()
            })
            .is_none()
        );
        for durations_ns in [
            vec![],
            vec![1, 0],
            vec![u64::MAX],
            vec![1; MAX_SEGMENTS + 1],
        ] {
            assert!(
                vod(&Status {
                    durations_ns,
                    ..ready()
                })
                .is_none()
            );
        }
        let mut status = ready();
        status.first_ns = 0;
        status.durations_ns = vec![u64::MAX, 1];
        assert!(vod(&status).is_none());
        status.durations_ns = vec![1_000_000_000; MAX_SEGMENTS];
        let text = vod(&status).unwrap();
        assert!(text.ends_with(&format!(
            "segments/{}.m4s\n#EXT-X-ENDLIST\n",
            MAX_SEGMENTS - 1
        )));
    }
}
