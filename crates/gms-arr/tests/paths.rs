// SPDX-License-Identifier: AGPL-3.0-or-later

//! Radarr 7.1.2 and Sonarr 4.0.20 API v3 expose absolute and relative paths.
//! These tests specify GMS's Unix media root policy for #48 and #49.

use gms_arr::{
    SnapshotError,
    paths::{file_path, relative_file},
};

#[test]
fn mapped_root_strips_only_an_exact_directory_boundary() {
    let remote = "/data/Movies/Amber/Wrong title.mkv";
    assert_eq!(
        relative_file("/data/Movies", remote),
        Ok("Amber/Wrong title.mkv")
    );
    assert_eq!(
        relative_file("/data/Movies/Amber", remote),
        Ok("Wrong title.mkv")
    );
    for root in [
        "/data/Movie",
        "/data/Movies/",
        "/data/Movies/Blue",
        remote,
        "/",
    ] {
        assert!(relative_file(root, remote).is_err());
    }
    for file in [
        "/data/Movies//clip.mp4",
        "/data/Movies/../clip.mp4",
        "/data/Movies/",
    ] {
        assert!(relative_file("/data/Movies", file).is_err());
    }
}

#[test]
fn absolute_and_relative_api_fields_identify_one_file_under_its_title_directory() {
    let dir = "/data/Shows/Quartz (2026)";
    let rel = "Season 01/Wrong name.mkv";
    let path = format!("{dir}/{rel}");
    for (absolute, relative) in [
        (Some(path.as_str()), Some(rel)),
        (None, Some(rel)),
        (Some(path.as_str()), None),
    ] {
        assert_eq!(file_path(dir, absolute, relative).unwrap(), path);
    }
    assert_eq!(file_path(dir, None, None), Err(SnapshotError::Incomplete));
    assert_eq!(
        file_path(dir, Some(&path), Some("Season 02/Wrong name.mkv")),
        Err(SnapshotError::Conflict)
    );
}

#[test]
fn conflicting_or_escaping_paths_never_fall_back_to_the_basename() {
    let dir = "/data/Movies/Amber";
    for invalid in [
        "/data/Movies/Amber Plus/clip.mp4",
        "/data/Movies/Other/clip.mp4",
        "clip.mp4",
        dir,
    ] {
        assert!(file_path(dir, Some(invalid), Some("clip.mp4")).is_err());
    }
    for relative in [
        "",
        "/clip.mp4",
        "Movie//clip.mp4",
        "Movie/./clip.mp4",
        "Movie/../clip.mp4",
        "..",
        "./clip.mp4",
        "C:/clip.mp4",
        "a\\b.mkv",
        "clip\0.mp4",
        "clip.mp4/",
    ] {
        assert!(file_path(dir, None, Some(relative)).is_err());
    }
    for root in ["", "/", "relative", "/mnt/../mnt", "/a//b", "/a/.", "/a/"] {
        assert!(file_path(root, None, Some("clip.mp4")).is_err());
    }
}
