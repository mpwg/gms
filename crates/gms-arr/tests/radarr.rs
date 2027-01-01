// SPDX-License-Identifier: AGPL-3.0-or-later

//! #48. Synthetic GET /api/v3/movie and /api/v3/moviefile responses based on
//! Radarr v7.1.2.11103, MovieResource and MovieFileResource in
//! https://raw.githubusercontent.com/Radarr/Radarr/v7.1.2.11103/src/Radarr.Api.V3/openapi.json.
//! Instance boundaries, conflict checks and exact source paths are GMS rules.

use gms_arr::{SnapshotError, radarr::snapshot};
use serde_json::json;

#[test]
fn malformed_movie_categories_reject_the_snapshot() {
    for (field, value) in [
        ("sortTitle", json!(false)),
        ("sortTitle", json!("Island\n")),
        ("genres", json!("Drama")),
        ("genres", json!(["Drama", "  "])),
        ("genres", json!(["Mystery", "D\0rama"])),
        ("genres", json!(["Drama", 42])),
    ] {
        let mut rows = json!([{"id":1,"title":"Island","path":"/movies/Island","hasFile":false}]);
        rows[0][field] = value;
        assert_eq!(
            snapshot(rows.to_string().as_bytes(), b"[]"),
            Err(SnapshotError::InvalidData),
            "{field}"
        );
    }
}

#[test]
fn repeated_movie_cannot_silently_change_categories() {
    for (field, value) in [("sortTitle", json!("Island")), ("genres", json!(["Drama"]))] {
        let movie = json!({"id":1,"title":"Island","path":"/movies/Island","hasFile":false});
        let mut rows = vec![movie; 2];
        rows[1][field] = value;
        assert_eq!(
            snapshot(&serde_json::to_vec(&rows).unwrap(), b"[]"),
            Err(SnapshotError::Conflict)
        );
    }
}

#[test]
fn movie_categories_keep_the_first_spelling_and_allow_missing_data() {
    let rows = br#"[
        {"id":1,"title":"Island","path":"/a","hasFile":false,"sortTitle":" Island, The ",
         "genres":[" Mystery ","Drama","Mystery","drama"]},
        {"id":1,"title":"Island","path":"/a","hasFile":false,"sortTitle":"Island, The",
         "genres":["Mystery","Drama"]},
        {"id":2,"title":"Oak","path":"/b","hasFile":false,"sortTitle":"  ","genres":null},
        {"id":3,"title":"Wave","path":"/c","movieFile":{"id":7,"relativePath":"Clip.mkv",
         "sortTitle":"Ignore","genres":["Ignore"]}}
    ]"#;
    let movies = snapshot(rows, b"[]").unwrap();
    assert_eq!(movies.len(), 3);
    assert_eq!(movies[0].sort_title.as_deref(), Some("Island, The"));
    assert_eq!(movies[0].genres, ["Mystery", "Drama"]);
    for movie in &movies[1..] {
        assert_eq!(movie.sort_title, None);
        assert!(movie.genres.is_empty());
    }
}

#[test]
fn movie_year_comes_only_from_the_movie_resource() {
    let movies = br#"[
        {"id":1,"title":"Island","path":"/movies/Island (2024)","movieFile":{"id":7,"relativePath":"1991.mkv","year":1991}},
        {"id":2,"title":"Wave","path":"/movies/Wave","hasFile":false,"year":0},
        {"id":3,"title":"Sky","path":"/movies/Sky","hasFile":false,"year":1},
        {"id":4,"title":"Oak","path":"/movies/Oak","hasFile":false,"year":9999}
    ]"#;
    let parsed = snapshot(movies, b"[]").unwrap();
    assert_eq!(
        parsed.iter().map(|movie| movie.year).collect::<Vec<_>>(),
        [None, None, Some(1), Some(9999)]
    );
}

#[test]
fn malformed_movie_year_rejects_the_snapshot() {
    for year in [
        json!(-1),
        json!(10000),
        json!("2025"),
        json!(2025.5),
        json!(true),
        json!(null),
    ] {
        let movies =
            json!([{"id":1,"title":"Island","path":"/movies/Island","hasFile":false,"year":year}]);
        assert_eq!(
            snapshot(movies.to_string().as_bytes(), b"[]"),
            Err(SnapshotError::InvalidData),
            "year {year}"
        );
    }
}

#[test]
fn repeated_movie_cannot_silently_change_year() {
    let movies = br#"[
        {"id":1,"title":"Island","path":"/movies/Island","hasFile":false,"year":2024},
        {"id":1,"title":"Island","path":"/movies/Island","hasFile":false,"year":2025}
    ]"#;
    assert_eq!(snapshot(movies, b"[]"), Err(SnapshotError::Conflict));
}

#[test]
fn t1_inline_file_keeps_the_api_title_and_exact_path_despite_an_unrelated_filename() {
    let movies = br#"[{
        "id":15, "title":"The Crossing", "path":"/movies/15", "tmdbId":72,
        "hasFile":true, "movieFileId":32, "year":2025, "futureField":{"enabled":true},
        "movieFile":{"id":32, "movieId":15, "relativePath":"Unknown.1991.mkv", "size":99}
    }]"#;
    let parsed = snapshot(movies, b"[]").unwrap();
    assert_eq!(parsed.len(), 1);
    let movie = &parsed[0];
    assert_eq!(movie.id.get(), 15);
    assert_eq!(movie.title, "The Crossing");
    assert_eq!(movie.year, Some(2025));
    assert_eq!(movie.path, "/movies/15");
    assert_eq!(movie.tmdb_id, Some(72));
    let file = movie.file.as_ref().unwrap();
    assert_eq!(file.id.get(), 32);
    assert_eq!(file.path, "/movies/15/Unknown.1991.mkv");
}

#[test]
fn t2_equal_numeric_ids_in_independent_snapshots_do_not_share_metadata() {
    let a = snapshot(
        br#"[{"id":2,"title":"Island","path":"/first","hasFile":true}]"#,
        br#"[{"id":4,"movieId":2,"path":"/first/local.mp4"}]"#,
    )
    .unwrap();
    let b = snapshot(
        br#"[{"id":2,"title":"Harbor","path":"/second","movieFileId":4}]"#,
        br#"[{"id":4,"movieId":2,"path":"/second/local.mp4"}]"#,
    )
    .unwrap();
    assert_eq!(a.len(), 1);
    assert_eq!(b.len(), 1);
    assert_eq!(a[0].title, "Island");
    assert_eq!(b[0].title, "Harbor");
    assert_eq!(a[0].file.as_ref().unwrap().path, "/first/local.mp4");
    assert_eq!(b[0].file.as_ref().unwrap().path, "/second/local.mp4");
}

#[test]
fn t3_same_title_and_basename_do_not_merge_files_from_distinct_directories() {
    let movies = br#"[
        {"id":1,"title":"Harbor","path":"/old","hasFile":null,"tmdbId":44},
        {"id":2,"title":"Harbor","path":"/new","tmdbId":44}
    ]"#;
    let files = br#"[
        {"id":8,"movieId":2,"path":"/new/clip.mkv"},
        {"id":9,"movieId":1,"path":"/old/clip.mkv"}
    ]"#;
    let parsed = snapshot(movies, files).unwrap();
    assert_eq!(parsed.len(), 2);
    let older = parsed.iter().find(|m| m.id.get() == 1).unwrap();
    let newer = parsed.iter().find(|m| m.id.get() == 2).unwrap();
    assert_eq!(older.file.as_ref().unwrap().path, "/old/clip.mkv");
    assert_eq!(newer.file.as_ref().unwrap().path, "/new/clip.mkv");
}

#[test]
fn matching_inline_and_list_files_and_unchanged_repeats_are_idempotent() {
    let movies = br#"[
        {"id":4,"title":"Island","path":"/a","movieFile":{"id":7,"relativePath":"clip.mkv"}},
        {"id":4,"title":"Island","path":"/a","movieFile":{"id":7,"relativePath":"clip.mkv"}}
    ]"#;
    let files = br#"[
        {"id":7,"movieId":4,"path":"/a/clip.mkv","future":42},
        {"id":7,"movieId":4,"relativePath":"clip.mkv"}
    ]"#;
    let parsed = snapshot(movies, files).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].file.as_ref().unwrap().id.get(), 7);
    assert_eq!(parsed, snapshot(movies, b"[]").unwrap());
}

#[test]
fn only_an_explicit_absence_can_clear_a_file() {
    let movies = br#"[
        {"id":1,"title":"One","path":"/a","hasFile":false,"tmdbId":0},
        {"id":2,"title":"Two","path":"/b","movieFileId":0,"hasFile":null},
        {"id":3,"title":"Three","path":"/c","movieFileId":0,"hasFile":false}
    ]"#;
    let parsed = snapshot(movies, b"[]").unwrap();
    assert_eq!(parsed.len(), 3);
    assert!(
        parsed
            .iter()
            .all(|m| m.file.is_none() && m.tmdb_id.is_none())
    );
    assert!(snapshot(b"[]", b"[]").unwrap().is_empty());
}

const MOVIE: &[u8] = br#"[{"id":1,"title":"One","path":"/a","movieFileId":7}]"#;
const FILE: &[u8] = br#"[{"id":7,"movieId":1,"relativePath":"clip.mkv"}]"#;

#[test]
fn movie_and_file_records_require_named_api_fields() {
    let movie_array = br#"[[1,"One","/a",null,7,true,null]]"#;
    let file_array = br#"[[7,1,"/a/clip.mkv",null]]"#;
    let inline_array =
        br#"[{"id":1,"title":"One","path":"/a","movieFile":[7,1,"/a/clip.mkv",null]}]"#;
    assert!(snapshot(movie_array, FILE).is_err());
    assert!(snapshot(MOVIE, file_array).is_err());
    assert!(snapshot(inline_array, b"[]").is_err());
}

#[test]
fn interrupted_or_incomplete_responses_never_yield_a_partial_snapshot() {
    for (movies, files) in [
        (&MOVIE[..MOVIE.len() - 1], FILE),
        (MOVIE, &FILE[..FILE.len() - 1]),
    ] {
        assert_eq!(snapshot(movies, files), Err(SnapshotError::InvalidJson));
    }
    for movies in [
        MOVIE,
        br#"[{"id":1,"title":"One","path":"/a","hasFile":true}]"#,
        br#"[{"id":1,"title":"One","path":"/a","hasFile":null}]"#,
        br#"[{"id":1,"title":"One","path":"/a"}]"#,
    ] {
        assert_eq!(snapshot(movies, b"[]"), Err(SnapshotError::Incomplete));
    }
    assert_eq!(snapshot(b"[]", FILE), Err(SnapshotError::Incomplete));
    assert_eq!(
        snapshot(
            MOVIE,
            br#"[{"id":7,"movieId":1,"originalFilePath":"/a/clip.mkv"}]"#
        ),
        Err(SnapshotError::Incomplete)
    );
    assert_eq!(
        snapshot(MOVIE, br#"[{"id":7,"path":"/a/clip.mkv"}]"#),
        Err(SnapshotError::Incomplete)
    );
}

#[test]
fn conflicting_ids_flags_paths_or_titles_are_rejected() {
    for movies in [
        br#"[{"id":1,"title":"One","path":"/a","hasFile":true,"movieFileId":0}]"#.as_slice(),
        br#"[{"id":1,"title":"One","path":"/a","hasFile":false,"movieFileId":7}]"#,
    ] {
        assert_eq!(snapshot(movies, b"[]"), Err(SnapshotError::Conflict));
    }
    for movies in [
        br#"[{"id":1,"title":"One","path":"/a","hasFile":false}]"#.as_slice(),
        br#"[{"id":1,"title":"One","path":"/a","movieFileId":0}]"#,
        br#"[{"id":1,"title":"One","path":"/a","movieFileId":8}]"#,
        br#"[{"id":1,"title":"One","path":"/a","movieFile":{"id":7,"movieId":2,"path":"/a/clip.mkv"}}]"#,
        br#"[{"id":1,"title":"One","path":"/a","movieFile":{"id":7,"path":"/a/other.mkv"}}]"#,
        br#"[{"id":1,"title":"One","path":"/a"},{"id":1,"title":"Two","path":"/a"}]"#,
    ] {
        assert_eq!(snapshot(movies, FILE), Err(SnapshotError::Conflict));
    }
    for files in [
        br#"[{"id":7,"movieId":1,"path":"/other/clip.mkv"}]"#.as_slice(),
        br#"[{"id":7,"movieId":1,"path":"/a/clip.mkv","relativePath":"other.mkv"}]"#,
        br#"[{"id":7,"movieId":1,"path":"/a/a.mkv"},{"id":7,"movieId":1,"path":"/a/b.mkv"}]"#,
    ] {
        assert_eq!(snapshot(MOVIE, files), Err(SnapshotError::Conflict));
    }
}

#[test]
fn distinct_movies_cannot_claim_one_file_id_or_one_exact_path() {
    let movies = br#"[{"id":1,"title":"One","path":"/a"},{"id":2,"title":"Two","path":"/a"}]"#;
    for files in [
        br#"[{"id":7,"movieId":1,"path":"/a/a.mkv"},{"id":7,"movieId":2,"path":"/a/b.mkv"}]"#
            .as_slice(),
        br#"[{"id":7,"movieId":1,"path":"/a/a.mkv"},{"id":8,"movieId":2,"path":"/a/a.mkv"}]"#,
    ] {
        assert_eq!(snapshot(movies, files), Err(SnapshotError::Conflict));
    }
}

#[test]
fn bad_ids_or_unusable_metadata_never_leak_input_in_errors() {
    for movies in [
        br#"[{"id":0,"title":"One","path":"/private","hasFile":false}]"#.as_slice(),
        br#"[{"id":-1,"title":"One","path":"/private","hasFile":false}]"#,
        br#"[{"id":2147483648,"title":"One","path":"/private","hasFile":false}]"#,
        br#"[{"id":1,"title":null,"path":"/private","hasFile":false}]"#,
        br#"[{"id":1,"title":"  ","path":"/private","hasFile":false}]"#,
        br#"[{"id":1,"title":"One\u0000","path":"/private","hasFile":false}]"#,
        br#"[{"id":1,"title":"One","path":"/private/../a","hasFile":false}]"#,
        br#"[{"id":1,"title":"One","path":"/private","tmdbId":-1,"hasFile":false}]"#,
        br#"[{"id":1,"title":"One","path":"/private","movieFileId":-1}]"#,
        br#"{"message":"private"}"#,
    ] {
        let error = snapshot(movies, b"[]").unwrap_err();
        assert!(!format!("{error} {error:?}").contains("private"));
    }
    for files in [
        br#"[{"id":0,"movieId":1,"relativePath":"clip.mkv"}]"#.as_slice(),
        br#"[{"id":7,"movieId":-1,"relativePath":"clip.mkv"}]"#,
        br#"[{"id":7,"movieId":1,"relativePath":"../clip.mkv"}]"#,
    ] {
        assert!(snapshot(MOVIE, files).is_err());
    }
}
