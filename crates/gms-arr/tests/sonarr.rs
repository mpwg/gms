// SPDX-License-Identifier: AGPL-3.0-or-later

//! #49. Synthetic GET /api/v3/{series,episode,episodefile} arrays from
//! Sonarr v4.0.20.3014's public API v3 schemas for SeriesResource,
//! EpisodeResource and EpisodeFileResource.
//! https://raw.githubusercontent.com/Sonarr/Sonarr/v4.0.20.3014/src/Sonarr.Api.V3/openapi.json

use gms_arr::{SnapshotError, sonarr::snapshot};
use serde_json::{Value, json};

const SERIES: &[u8] = br#"[{"id":7,"title":"Wave","path":"/shows/Wave","tvdbId":1234}]"#;
const EPISODES: &[u8] = br#"[
    {"id":22,"seriesId":7,"seasonNumber":1,"episodeNumber":2,"title":"Two","episodeFileId":81,"hasFile":true},
    {"id":23,"seriesId":7,"seasonNumber":1,"episodeNumber":3,"title":"Three","episodeFileId":81}
]"#;
const FILES: &[u8] = br#"[
    {"id":81,"seriesId":7,"seasonNumber":1,"relativePath":"S09E14.mkv","futureField":true}
]"#;

#[test]
fn series_episode_and_file_must_be_named_objects() {
    let show = br#"[[7,"Wave","/shows/Wave",1234]]"#;
    let episode = br#"[[22,7,"Two",1,2,81,true,null]]"#;
    let file = br#"[[81,7,1,null,"S09E14.mkv"]]"#;
    let inline = br#"[{"id":22,"seriesId":7,"seasonNumber":1,"episodeNumber":2,"title":"Two","episodeFileId":81,"episodeFile":[81,7,1,null,"S09E14.mkv"]}]"#;
    assert!(snapshot(show, EPISODES, FILES).is_err());
    assert!(snapshot(SERIES, episode, FILES).is_err());
    assert!(snapshot(SERIES, EPISODES, file).is_err());
    assert!(snapshot(SERIES, inline, FILES).is_err());
}

#[test]
fn shared_file_is_linked_by_id_even_when_the_filename_disagrees() {
    let result = snapshot(SERIES, EPISODES, FILES).unwrap();
    assert_eq!(result.len(), 1);
    let show = &result[0];
    assert_eq!(show.id.get(), 7);
    assert_eq!(show.tvdb_id, Some(1234));
    assert_eq!(show.title, "Wave");
    assert_eq!(show.path, "/shows/Wave");
    assert_eq!(show.episodes.len(), 2);
    for (episode, (id, number, title)) in
        show.episodes.iter().zip([(22, 2, "Two"), (23, 3, "Three")])
    {
        assert_eq!(episode.id.get(), id);
        assert_eq!(episode.title, title);
        assert_eq!(episode.season_number, 1);
        assert_eq!(episode.episode_number, number);
        let file = episode.file.as_ref().unwrap();
        assert_eq!(file.id.get(), 81);
        assert_eq!(file.path, "/shows/Wave/S09E14.mkv");
    }
    assert_eq!(snapshot(SERIES, EPISODES, FILES).unwrap(), result);
}

#[test]
fn rename_changes_only_the_path_on_both_episodes() {
    let renamed = br#"[{"id":81,"seriesId":7,"path":"/shows/Wave/Combined.mkv"}]"#;
    let mut expected = snapshot(SERIES, EPISODES, FILES).unwrap();
    for episode in &mut expected[0].episodes {
        episode.file.as_mut().unwrap().path = "/shows/Wave/Combined.mkv".into();
    }
    assert_eq!(snapshot(SERIES, EPISODES, renamed).unwrap(), expected);
}

#[test]
fn interrupted_episode_list_is_rejected_then_retry_includes_the_new_episode_once() {
    let retry = br#"[
        {"id":22,"seriesId":7,"seasonNumber":1,"episodeNumber":2,"title":"Two","episodeFileId":81},
        {"id":23,"seriesId":7,"seasonNumber":1,"episodeNumber":3,"title":"Three","episodeFileId":81},
        {"id":24,"seriesId":7,"seasonNumber":1,"episodeNumber":4,"title":"Four","episodeFileId":0,"hasFile":false},
        {"id":24,"seriesId":7,"seasonNumber":1,"episodeNumber":4,"title":"Four","episodeFileId":0,"hasFile":false}
    ]"#;
    assert_eq!(
        snapshot(SERIES, &retry[..retry.len() - 1], FILES),
        Err(SnapshotError::InvalidJson)
    );
    let result = snapshot(SERIES, retry, FILES).unwrap();
    let episodes = &result[0].episodes;
    assert_eq!(
        episodes.iter().map(|ep| ep.id.get()).collect::<Vec<_>>(),
        [22, 23, 24]
    );
    assert_eq!(episodes[2].file, None);
}

fn changed(input: &[u8], field: &str, value: Value) -> Vec<u8> {
    let mut list: Value = serde_json::from_slice(input).unwrap();
    list[0][field] = value;
    serde_json::to_vec(&list).unwrap()
}

#[test]
fn malformed_series_categories_reject_the_snapshot() {
    for (field, value) in [
        ("sortTitle", json!(42)),
        ("sortTitle", json!("Wave\t")),
        ("genres", json!(false)),
        ("genres", json!(["Drama", ""])),
        ("genres", json!(["Drama", "Sci\u{85}Fi"])),
        ("genres", json!(["Mystery", null])),
    ] {
        let series = changed(SERIES, field, value);
        assert_eq!(
            snapshot(&series, EPISODES, FILES),
            Err(SnapshotError::InvalidData),
            "{field}"
        );
    }
}

#[test]
fn repeated_series_cannot_silently_change_categories() {
    for (field, value) in [("sortTitle", json!("Wave")), ("genres", json!(["Drama"]))] {
        let mut rows: Vec<Value> = serde_json::from_slice(SERIES).unwrap();
        rows.push(rows[0].clone());
        rows[1][field] = value;
        assert_eq!(
            snapshot(&serde_json::to_vec(&rows).unwrap(), EPISODES, FILES),
            Err(SnapshotError::Conflict)
        );
    }
}

#[test]
fn series_categories_are_normalized_before_merging_and_ignore_episode_fields() {
    let rows = br#"[
        {"id":7,"title":"Wave","path":"/shows/Wave","sortTitle":" Wave, The ",
         "genres":[" Drama ","Mystery","drama"]},
        {"id":7,"title":"Wave","path":"/shows/Wave","sortTitle":"Wave, The",
         "genres":["Drama","Mystery"]}
    ]"#;
    let shows = snapshot(rows, EPISODES, FILES).unwrap();
    assert_eq!(shows.len(), 1);
    assert_eq!(shows[0].sort_title.as_deref(), Some("Wave, The"));
    assert_eq!(shows[0].genres, ["Drama", "Mystery"]);
    let episodes = changed(EPISODES, "genres", json!(["Ignore"]));
    for title in [json!(null), json!("  ")] {
        let rows = changed(SERIES, "sortTitle", title);
        let shows = snapshot(&rows, &episodes, FILES).unwrap();
        assert_eq!(shows[0].sort_title, None);
        assert!(shows[0].genres.is_empty());
    }
}

#[test]
fn series_year_comes_only_from_the_series_resource() {
    let episodes = changed(EPISODES, "year", json!(1991));
    let absent = snapshot(SERIES, &episodes, FILES).unwrap();
    assert_eq!(absent[0].year, None);
    for (year, expected) in [
        (0, None),
        (1, Some(1)),
        (2025, Some(2025)),
        (9999, Some(9999)),
    ] {
        let series = changed(SERIES, "year", json!(year));
        let shows = snapshot(&series, &episodes, FILES).unwrap();
        assert_eq!(shows[0].year, expected);
    }
}

#[test]
fn malformed_series_year_rejects_the_snapshot() {
    for year in [
        json!(-1),
        json!(10000),
        json!("2025"),
        json!(2025.5),
        json!(true),
        json!(null),
    ] {
        let series = changed(SERIES, "year", year.clone());
        assert_eq!(
            snapshot(&series, EPISODES, FILES),
            Err(SnapshotError::InvalidData),
            "year {year}"
        );
    }
}

#[test]
fn repeated_series_cannot_silently_change_year() {
    let series = br#"[
        {"id":7,"title":"Wave","path":"/shows/Wave","year":2024},
        {"id":7,"title":"Wave","path":"/shows/Wave","year":2025}
    ]"#;
    assert_eq!(
        snapshot(series, EPISODES, FILES),
        Err(SnapshotError::Conflict)
    );
}

#[test]
fn explicitly_fileless_specials_are_kept_without_an_external_id() {
    let series = changed(SERIES, "tvdbId", json!(0));
    let special = br#"[{"id":11,"seriesId":7,"seasonNumber":0,"episodeNumber":1,"title":"Behind the scenes","hasFile":false}]"#;
    let result = snapshot(&series, special, b"[]").unwrap();
    assert_eq!(result[0].tvdb_id, None);
    assert_eq!(result[0].episodes[0].file, None);
    assert_eq!(result[0].episodes[0].season_number, 0);
    let missing = br#"[{"id":11,"seriesId":7,"seasonNumber":0,"episodeNumber":1,"title":"Behind the scenes"}]"#;
    assert_eq!(
        snapshot(&series, missing, b"[]"),
        Err(SnapshotError::Incomplete)
    );
}

#[test]
fn file_and_owner_lists_must_cover_every_reference_in_both_directions() {
    for (shows, episodes, files) in [
        (SERIES, EPISODES, b"[]".as_slice()),
        (SERIES, b"[]", FILES),
        (b"[]", EPISODES, FILES),
    ] {
        assert_eq!(
            snapshot(shows, episodes, files),
            Err(SnapshotError::Incomplete)
        );
    }
}

#[test]
fn file_relationships_cannot_cross_series_or_seasons() {
    for (field, value) in [("seriesId", 8), ("seasonNumber", 2)] {
        let files = changed(FILES, field, json!(value));
        assert_eq!(
            snapshot(SERIES, EPISODES, &files),
            Err(SnapshotError::Conflict)
        );
    }
}

#[test]
fn two_file_ids_cannot_claim_the_same_path() {
    let files = br#"[
        {"id":81,"seriesId":7,"relativePath":"S09E14.mkv"},
        {"id":82,"seriesId":7,"path":"/shows/Wave/S09E14.mkv"}
    ]"#;
    let episodes = changed(EPISODES, "episodeFileId", json!(82));
    assert_eq!(
        snapshot(SERIES, &episodes, files),
        Err(SnapshotError::Conflict)
    );
}

#[test]
fn contradictory_or_incomplete_episode_file_metadata_cannot_unlink_a_file() {
    for (field, value) in [
        ("hasFile", json!(false)),
        ("episodeFileId", json!(0)),
        ("episodeFileId", json!(null)),
        ("episodeFile", json!({"id":82})),
        ("episodeFile", json!({"id":81,"seriesId":8})),
        ("episodeFile", json!({"id":81,"seasonNumber":2})),
        ("episodeFile", json!({"id":81,"relativePath":"Other.mkv"})),
    ] {
        let episodes = changed(EPISODES, field, value);
        assert!(snapshot(SERIES, &episodes, FILES).is_err(), "{field}");
    }
    let expanded = changed(
        EPISODES,
        "episodeFile",
        json!({"id":81,"seriesId":7,"path":"/shows/Wave/S09E14.mkv"}),
    );
    assert_eq!(
        snapshot(SERIES, &expanded, FILES).unwrap(),
        snapshot(SERIES, EPISODES, FILES).unwrap()
    );
    assert_eq!(
        snapshot(SERIES, &expanded, b"[]"),
        Err(SnapshotError::Incomplete)
    );
}

#[test]
fn resource_ids_are_positive_and_required_metadata_is_usable() {
    for (field, value) in [
        ("id", json!(0)),
        ("title", json!("  ")),
        ("tvdbId", json!(-1)),
        ("path", json!("/a/../b")),
    ] {
        let series = changed(SERIES, field, value);
        assert_eq!(
            snapshot(&series, b"[]", b"[]"),
            Err(SnapshotError::InvalidData),
            "{field}"
        );
    }
    for (field, value) in [
        ("id", json!(-1)),
        ("seriesId", json!(0)),
        ("episodeFileId", json!(-1)),
        ("seasonNumber", json!(-1)),
        ("episodeNumber", json!(-1)),
        ("title", json!("\0")),
    ] {
        let episodes = changed(EPISODES, field, value);
        assert_eq!(
            snapshot(SERIES, &episodes, FILES),
            Err(SnapshotError::InvalidData),
            "{field}"
        );
    }
    let files = changed(FILES, "id", json!(2147483648_i64));
    assert_eq!(
        snapshot(SERIES, EPISODES, &files),
        Err(SnapshotError::InvalidData)
    );
}

#[test]
fn repeated_rows_coalesce_but_disagreeing_ids_or_episode_numbers_are_rejected() {
    for index in 0..3 {
        let mut lists = [SERIES, EPISODES, FILES];
        let mut rows: Vec<Value> = serde_json::from_slice(lists[index]).unwrap();
        rows.push(rows[0].clone());
        let twice = serde_json::to_vec(&rows).unwrap();
        lists[index] = &twice;
        assert_eq!(
            snapshot(lists[0], lists[1], lists[2]).unwrap(),
            snapshot(SERIES, EPISODES, FILES).unwrap()
        );
        rows[0][["title", "title", "relativePath"][index]] = json!("Another");
        let conflict = serde_json::to_vec(&rows).unwrap();
        lists[index] = &conflict;
        assert_eq!(
            snapshot(lists[0], lists[1], lists[2]),
            Err(SnapshotError::Conflict)
        );
    }
    let collision = changed(EPISODES, "episodeNumber", json!(3));
    assert_eq!(
        snapshot(SERIES, &collision, FILES),
        Err(SnapshotError::Conflict)
    );
}

#[test]
fn episode_tvdb_ids_must_be_nonnegative_int32_or_unknown() {
    for invalid in [json!(-1), json!(2147483648u64), json!("42"), json!(1.5)] {
        let episodes = changed(EPISODES, "tvdbId", invalid.clone());
        assert!(snapshot(SERIES, &episodes, FILES).is_err(), "{invalid}");
    }
    for value in [json!(null), json!(0), json!(42)] {
        let episodes = changed(EPISODES, "tvdbId", value);
        snapshot(SERIES, &episodes, FILES).unwrap();
    }
}
