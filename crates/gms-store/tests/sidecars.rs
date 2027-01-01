// SPDX-License-Identifier: AGPL-3.0-or-later

//! Synthetic NFO fixtures for the Jellyfin 12.4.0 naming conventions.
//! https://jellyfin.org/docs/general/server/metadata/nfo/

use std::{fs, os::unix::fs::symlink, path::Path};

use gms_arr::nfo::{Document, Id, Kind, MAX_BYTES};
use gms_store::sidecars::{Error, read};

const MOVIE: &str = "<movie><title>Amber</title><tmdbid>31</tmdbid></movie>";

#[test]
fn movie_sidecar_uses_the_entire_stem_and_leaves_files_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let relative = Path::new("Amber.2025.MP4");
    fs::write(root.join(relative), b"media").unwrap();
    fs::write(root.join("Amber.nfo"), "<movie/>").unwrap();
    fs::write(root.join("movie.nfo"), "<movie/>").unwrap();
    assert_eq!(read(&root, relative, Kind::Movie), Ok(None));

    fs::write(root.join("Amber.2025.nfo"), MOVIE).unwrap();
    assert_eq!(
        read(&root, relative, Kind::Movie),
        Ok(Some(Document {
            kind: Kind::Movie,
            title: Some("Amber".into()),
            year: None,
            ids: vec![Id::Tmdb(31)],
        }))
    );
    assert_eq!(fs::read(root.join(relative)).unwrap(), b"media");
    assert_eq!(
        fs::read_to_string(root.join("Amber.2025.nfo")).unwrap(),
        MOVIE
    );
}

#[test]
fn movie_folder_metadata_can_supply_missing_fields_but_cannot_replace_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let folder = root.join("Amber");
    fs::create_dir(&folder).unwrap();
    let lookup = || read(&root, Path::new("Amber/Cut.mkv"), Kind::Movie);
    let folder_nfo = folder.join("movie.nfo");
    fs::write(
        &folder_nfo,
        "<movie><year>2025</year><tmdbid>31</tmdbid><tvdbid>54</tvdbid></movie>",
    )
    .unwrap();
    assert_eq!(lookup().unwrap().unwrap().year, Some(2025));
    fs::write(folder.join("Cut.nfo"), MOVIE).unwrap();
    assert_eq!(
        lookup(),
        Ok(Some(Document {
            kind: Kind::Movie,
            title: Some("Amber".into()),
            year: Some(2025),
            ids: vec![Id::Tmdb(31), Id::Tvdb(54)],
        }))
    );
    for conflicting in ["<tmdbid>32</tmdbid>", "<title>Blue</title>"] {
        fs::write(&folder_nfo, format!("<movie>{conflicting}</movie>")).unwrap();
        assert_eq!(lookup(), Err(Error::Conflict));
    }
    fs::write(&folder_nfo, "<movie>").unwrap();
    assert_eq!(lookup(), Err(Error::InvalidDocument));
}

#[test]
fn complementary_metadata_preserves_ambiguous_ids_for_review() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = root.join("Amber");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("movie.nfo"),
        "<movie><tmdbid>31</tmdbid><tmdbid>32</tmdbid></movie>",
    )
    .unwrap();
    fs::write(dir.join("Cut.nfo"), "<movie><year>2025</year></movie>").unwrap();
    let movie = read(&root, Path::new("Amber/Cut.mp4"), Kind::Movie)
        .unwrap()
        .unwrap();
    assert_eq!(movie.ids, [Id::Tmdb(31), Id::Tmdb(32)]);
    assert_eq!(movie.year, Some(2025));
}

#[test]
fn series_and_episode_ids_never_cross_scopes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let show = root.join("Blue");
    fs::create_dir(&show).unwrap();
    fs::write(
        show.join("tvshow.nfo"),
        "<tvshow><tvdbid>81</tvdbid></tvshow>",
    )
    .unwrap();
    fs::write(show.join("movie.nfo"), MOVIE).unwrap();
    let episode = || read(&root, Path::new("Blue/Pilot.mkv"), Kind::Episode);
    assert_eq!(episode(), Ok(None));
    let pilot = show.join("Pilot.nfo");
    fs::write(
        &pilot,
        "<episodedetails><tvdbid>92</tvdbid></episodedetails>",
    )
    .unwrap();
    assert_eq!(episode().unwrap().unwrap().ids, [Id::Tvdb(92)]);
    let series = read(&root, Path::new("Blue/tvshow.nfo"), Kind::TvShow);
    assert_eq!(series.unwrap().unwrap().ids, [Id::Tvdb(81)]);
    fs::write(pilot, "<tvshow><tvdbid>81</tvdbid></tvshow>").unwrap();
    assert_eq!(episode(), Err(Error::WrongKind));
    for path in ["tvshow.nfo", "Blue", "Blue/Pilot.mkv", "Blue/Pilot.nfo"] {
        assert_eq!(
            read(&root, Path::new(path), Kind::TvShow),
            Err(Error::InvalidPath)
        );
    }
}

#[test]
fn invalid_paths_and_non_regular_sidecars_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let movie = |name: &str| read(&root, Path::new(name), Kind::Movie);
    for path in [
        "",
        "/Amber.mp4",
        "../Amber.mkv",
        "A/../B.mp4",
        "A/./B.mp4",
        "A//B.mkv",
        "A\\B.mp4",
        "A.mp4/",
        "A.nfo",
        "A.avi",
        "A",
    ] {
        assert_eq!(movie(path), Err(Error::InvalidPath), "{path}");
    }
    fs::create_dir(root.join("Folder.nfo")).unwrap();
    assert_eq!(movie("Folder.mp4"), Err(Error::Unavailable));
    fs::create_dir(root.join("Actual")).unwrap();
    fs::write(root.join("Actual/movie.nfo"), MOVIE).unwrap();
    symlink("Actual/movie.nfo", root.join("Link.nfo")).unwrap();
    symlink("Actual", root.join("Alias")).unwrap();
    symlink("Nothing.nfo", root.join("Dangling.nfo")).unwrap();
    for path in ["Link.mkv", "Alias/Amber.mp4", "Dangling.mp4"] {
        assert_eq!(movie(path), Err(Error::Unavailable), "{path}");
    }
}

#[test]
fn missing_sidecar_requires_an_accessible_media_directory() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let movie = || read(&root, Path::new("Amber/Cut.mkv"), Kind::Movie);
    fs::create_dir(root.join("Amber")).unwrap();
    assert_eq!(movie(), Ok(None));
    fs::remove_dir(root.join("Amber")).unwrap();
    assert_eq!(movie(), Err(Error::Unavailable));
    temp.close().unwrap();
    assert_eq!(movie(), Err(Error::Unavailable));
}

#[test]
fn oversize_document_is_rejected_even_if_its_prefix_is_valid() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("Amber.nfo");
    let lookup = || read(&root, Path::new("Amber.mp4"), Kind::Movie);
    let mut bytes = MOVIE.as_bytes().to_vec();
    bytes.resize(MAX_BYTES, b' ');
    fs::write(&path, &bytes).unwrap();
    assert_eq!(lookup().unwrap().unwrap().ids, [Id::Tmdb(31)]);
    bytes.push(b' ');
    fs::write(path, bytes).unwrap();
    assert_eq!(lookup(), Err(Error::TooLarge));
}
