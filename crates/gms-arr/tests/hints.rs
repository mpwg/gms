// SPDX-License-Identifier: AGPL-3.0-or-later

//! #50. Synthetic names for Jellyfin 12.4.0 using the public naming guides.
//! <https://jellyfin.org/docs/general/server/metadata/identifiers/>
//! <https://jellyfin.org/docs/general/server/media/movies/>
//! <https://jellyfin.org/docs/general/server/media/shows/>
//! GMS preserves evidence without choosing a match.

use gms_arr::SnapshotError;
use gms_arr::hints::{
    Hint,
    Source::{self, File, Folder},
    Value::{self, Imdb, TitleYear, Tmdb, Tvdb},
    from_path,
};

fn hint(source: Source, value: Value<'_>) -> Hint<'_> {
    Hint { source, value }
}

#[test]
fn conflicting_names_and_ids_are_retained_in_path_order() {
    let path = "Movies/Agate (2025) [tmdbid-73] [imdb-tt0000042]/Agate (2026) {TMDB-74} (tvdbid-94) [tmdb-75] - 2160p.mkv";
    assert_eq!(
        from_path(path).unwrap(),
        [
            hint(
                Folder(1),
                TitleYear {
                    title: "Agate",
                    year: 2025
                }
            ),
            hint(Folder(1), Tmdb(73)),
            hint(Folder(1), Imdb("tt0000042")),
            hint(
                File,
                TitleYear {
                    title: "Agate",
                    year: 2026
                }
            ),
            hint(File, Tmdb(74)),
            hint(File, Tvdb(94)),
            hint(File, Tmdb(75)),
        ]
    );
}

#[test]
fn folder_positions_distinguish_series_and_season_from_episode_ids() {
    let path = "Éclat (Nord) (2024) {tvdb-61}/Season 01 [tvdbid-62]/S01E03-E04 (tvdb-63) [imdbid-tt12345678].mkv";
    assert_eq!(
        from_path(path).unwrap(),
        [
            hint(
                Folder(0),
                TitleYear {
                    title: "Éclat (Nord)",
                    year: 2024
                }
            ),
            hint(Folder(0), Tvdb(61)),
            hint(Folder(1), Tvdb(62)),
            hint(File, Tvdb(63)),
            hint(File, Imdb("tt12345678")),
        ]
    );
}

#[test]
fn matching_folder_and_file_tags_still_have_distinct_sources() {
    assert_eq!(
        from_path("Onyx [tmdb-1]/Onyx [tmdb-1] - Original.mp4").unwrap(),
        [hint(Folder(0), Tmdb(1)), hint(File, Tmdb(1))]
    );
}

#[test]
fn unsafe_paths_reject_the_whole_input_including_a_valid_basename() {
    for path in [
        "",
        "/Agate (2026).mkv",
        "A//[tmdb-8].mkv",
        "./[tmdb-8].mkv",
        "A/../[tmdb-8].mkv",
        "A/./[tmdb-8].mkv",
        "C:/[tmdb-8].mkv",
        "A\\[tmdb-8].mkv",
        "A\0[tmdb-8].mkv",
        "A\n[tmdb-8].mkv",
        "[tmdb-8]/",
    ] {
        assert_eq!(from_path(path), Err(SnapshotError::InvalidData));
    }
}

#[test]
fn numbers_and_unlabelled_text_are_not_external_ids_or_release_dates() {
    for path in [
        "Harbor 2025/Season 03/Harbor S03E02 [2160p] - 5.1.mkv",
        "Harbor tt0000042 tmdb-73 tvdb-2.mkv",
        "Harbor [2025] [73] [tt0000042] [x-tmdb-12].mp4",
        "Harbor (1080).mp4",
        "Harbor (2160).mp4",
        "Harbor (42).mp4",
        "Harbor (02025).mp4",
        "(2025).mkv",
    ] {
        assert!(from_path(path).unwrap().is_empty(), "{path}");
    }
}

#[test]
fn malformed_tags_do_not_shadow_valid_identifiers() {
    for invalid in [
        "[tmdb-0]",
        "(tvdb--5)",
        "{tmdbid-+1}",
        "[tvdb-2147483648]",
        "[imdb-]",
        "[imdbid-1234]",
        "[imdb-tt42]",
        "[imdb-tt0000000]",
        "[imdb-nm1234567]",
        "[imdb-tt1234567x]",
        "[imdb-tt１２３４５６７]",
        "[tmdb-42)",
        "{tvdb-42",
        "(tmdb-42p)",
        "[tvdb- 3]",
    ] {
        let path = format!("Citrine {invalid} [tmdbid-57].mp4");
        assert_eq!(
            from_path(&path).unwrap(),
            [hint(File, Tmdb(57))],
            "{invalid}"
        );
    }
}

#[test]
fn a_title_year_pair_needs_no_provider_and_preserves_numbers_in_the_title() {
    assert_eq!(
        from_path("Studio 1080 (2025) - 2160p.mp4").unwrap(),
        [hint(
            File,
            TitleYear {
                title: "Studio 1080",
                year: 2025
            }
        )]
    );
}
