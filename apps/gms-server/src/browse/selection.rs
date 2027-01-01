// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Jellyfin 12.4.0 GetItems contract uses different list delimiters for
//! genres and years. Repeated parameters contribute to the same selection.

use gms_store::browse::SortDirection;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Selection {
    pub years: Vec<i32>,
    pub genres: Vec<String>,
    pub genre_ids: Vec<Uuid>,
    pub sort_name: Option<SortDirection>,
}

impl Selection {
    pub(super) fn parse(query: &str) -> Result<Self, ()> {
        let mut selection = Self::default();
        let mut by_title = None;
        let mut direction = None;
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            if key.eq_ignore_ascii_case("genres") {
                for genre in value.split('|').map(str::trim).filter(|s| !s.is_empty()) {
                    if genre.contains('\0') {
                        return Err(());
                    }
                    selection.genres.push(genre.to_owned());
                }
            } else if key.eq_ignore_ascii_case("genreIds") {
                // Jellyfin 12.4.0 splits IDs on commas and skips malformed tokens.
                // A pipe belongs to the token despite the OpenAPI description.
                selection.genre_ids.extend(
                    value
                        .split(',')
                        .filter_map(|id| Uuid::parse_str(id.trim()).ok()),
                );
            } else if key.eq_ignore_ascii_case("years") {
                for year in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    selection.years.push(year.parse().map_err(|_| ())?);
                }
            } else if key.eq_ignore_ascii_case("sortBy") {
                by_title.get_or_insert_with(|| first(&value, "SortName"));
            } else if key.eq_ignore_ascii_case("sortOrder") {
                direction.get_or_insert_with(|| {
                    if first(&value, "Descending") {
                        SortDirection::Descending
                    } else {
                        SortDirection::Ascending
                    }
                });
            }
        }
        if by_title == Some(true) {
            selection.sort_name = Some(direction.unwrap_or(SortDirection::Ascending));
        }
        Ok(selection)
    }
}

// Only the primary sort is supported. A later field must never override it.
fn first(values: &str, expected: &str) -> bool {
    values
        .split(',')
        .next()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case(expected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn genre_ids_keep_valid_neighbors_across_lists_and_repeated_parameters() {
        let [a, b, c, d] = [1, 2, 3, 4].map(Uuid::from_u128);
        let query = format!("GenreIds={},wrong,{b}&genreids={c},{d}%7Cwrong", a.simple());
        assert_eq!(Selection::parse(&query).unwrap().genre_ids, [a, b, c]);
    }
}
