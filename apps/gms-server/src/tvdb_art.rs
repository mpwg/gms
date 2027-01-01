// SPDX-License-Identifier: AGPL-3.0-or-later

//! TheTVDB v4 movie and series artwork.

use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU32,
};

use gms_store::{artwork::Kind, catalog::ItemKind};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::provider_art::{Asset, Error, MAX_IMAGES, object};

#[derive(Deserialize)]
struct Response<'a> {
    status: String,
    #[serde(borrow)]
    data: &'a RawValue,
}

fn data(bytes: &[u8]) -> Result<&[u8], Error> {
    let response: Response<'_> = object(bytes)?;
    if response.status != "success" {
        return Err(Error);
    }
    Ok(response.data.get().as_bytes())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtworkType {
    id: i64,
    name: String,
    record_type: String,
}

fn categories(bytes: &[u8]) -> Result<HashMap<i64, ArtworkType>, Error> {
    let rows: Vec<&RawValue> = serde_json::from_slice(data(bytes)?).map_err(|_| Error)?;
    if rows.is_empty() || rows.len() > MAX_IMAGES {
        return Err(Error);
    }
    let mut types = HashMap::new();
    for raw in rows {
        let mut row: ArtworkType = object(raw.get().as_bytes())?;
        row.name.make_ascii_lowercase();
        if row.id <= 0 || types.insert(row.id, row).is_some() {
            return Err(Error);
        }
    }
    Ok(types)
}

#[derive(Deserialize)]
struct Extended<'a> {
    id: i32,
    #[serde(borrow)]
    artworks: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Artwork {
    id: i64,
    #[serde(rename = "type")]
    category: i64,
    image: String,
    language: Option<String>,
    includes_text: Option<bool>,
    #[serde(rename = "width")]
    _width: Option<NonZeroU32>,
    #[serde(rename = "height")]
    _height: Option<NonZeroU32>,
    movie_id: Option<i32>,
    series_id: Option<i32>,
    episode_id: Option<i32>,
    season_id: Option<i32>,
    network_id: Option<i32>,
    people_id: Option<i32>,
    series_people_id: Option<i32>,
}

impl Artwork {
    // MovieExtendedRecord uses ArtworkBaseRecord. The series endpoint
    // may additionally identify the owning entity on each artwork.
    fn check_owner(&self, kind: ItemKind, expected_id: i32) -> Result<(), Error> {
        let (owner, other) = match kind {
            ItemKind::Movie => (self.movie_id, self.series_id),
            ItemKind::Series => (self.series_id, self.movie_id),
            _ => return Err(Error),
        };
        let unrelated = [
            other,
            self.episode_id,
            self.season_id,
            self.network_id,
            self.people_id,
            self.series_people_id,
        ];
        if self.id <= 0
            || owner.is_some_and(|id| id != expected_id)
            || unrelated.into_iter().flatten().any(|id| id != 0)
        {
            return Err(Error);
        }
        Ok(())
    }
}

// GMS only accepts full HTTPS references in this CDN namespace. Validate
// the literal path before URL normalization can hide dot or slash segments.
fn path(image: &str) -> Result<&str, Error> {
    let path = image
        .strip_prefix("https://artworks.thetvdb.com")
        .ok_or(Error)?;
    let stem = path
        .strip_prefix("/banners/")
        .and_then(|s| s.strip_suffix(".jpg"))
        .ok_or(Error)?;
    if path.len() > 512
        || stem.split('/').any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
    {
        return Err(Error);
    }
    Ok(path)
}

pub(super) fn tvdb(
    kind: ItemKind,
    expected_id: i32,
    body: &[u8],
    types: &[u8],
) -> Result<Vec<Asset>, Error> {
    let record = match kind {
        ItemKind::Movie => "movie",
        ItemKind::Series => "series",
        _ => return Err(Error),
    };
    let extended: Extended<'_> = object(data(body)?)?;
    if expected_id <= 0 || extended.id != expected_id || extended.artworks.len() > MAX_IMAGES {
        return Err(Error);
    }
    let categories = categories(types)?;
    let mut images = Vec::new();
    let mut ids = HashMap::new();
    let mut paths = HashSet::new();
    for raw in extended.artworks {
        let row: Artwork = object(raw.get().as_bytes())?;
        let category = categories.get(&row.category).ok_or(Error)?;
        // The API documents a type lookup, not fixed numeric IDs.
        let image_kind = match category.name.as_str() {
            "poster" | "posters" => Kind::Primary,
            "background" | "backgrounds" => Kind::Backdrop,
            _ => continue,
        };
        if !category.record_type.eq_ignore_ascii_case(record) {
            return Err(Error);
        }
        row.check_owner(kind, expected_id)?;
        let language = match row.language.as_deref() {
            None | Some("") if row.includes_text == Some(false) => None,
            Some(code) if code.len() == 3 && code.bytes().all(|b| b.is_ascii_alphabetic()) => {
                Some(code.to_ascii_lowercase())
            }
            _ => return Err(Error),
        };
        let asset = Asset {
            kind: image_kind,
            id: path(&row.image)?.to_owned(),
            language,
        };
        if let Some(&index) = ids.get(&row.id) {
            if images[index] != asset {
                return Err(Error);
            }
        } else {
            if !paths.insert(asset.id.clone()) {
                return Err(Error);
            }
            ids.insert(row.id, images.len());
            images.push(asset);
        }
    }
    Ok(images)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ItemKind::{Movie, Series};
    use serde_json::json;

    // TheTVDB v4 /artwork/types and /{movies,series}/{id}/extended.
    // https://raw.githubusercontent.com/thetvdb/v4-api/main/docs/swagger.yml
    // https://support.thetvdb.com/kb/faq.php?cid=17
    // Synthetic type IDs, item IDs and image paths. No downloads.
    const TYPES: &[u8] = br#"{"status":"success","data":[
        {"id":41,"recordType":"movie","name":"Poster"},
        {"id":42,"recordType":"series","name":"Background"},
        {"id":43,"recordType":"series","name":"Banner"}
    ]}"#;

    #[test]
    fn movie_uses_the_mapped_full_image_once_without_aliases_or_previews() {
        let body = br#"{"status":"success","data":{
            "id":9,"name":"Sky","aliases":[{"name":"Alternate"}],
            "image":"https://artworks.thetvdb.com/banners/other.jpg",
            "artworks":[
                {"id":91,"type":41,"image":"https://artworks.thetvdb.com/banners/v4/movie/9/posters/a.jpg",
                 "language":"eng","includesText":true,"height":1200,"width":800,
                 "thumbnail":"https://artworks.thetvdb.com/banners/preview.jpg"},
                {"id":91,"type":41,"image":"https://artworks.thetvdb.com/banners/v4/movie/9/posters/a.jpg",
                 "language":"eng","includesText":true}
            ]
        }}"#;
        assert_eq!(
            tvdb(Movie, 9, body, TYPES).unwrap(),
            [Asset {
                kind: Kind::Primary,
                id: "/banners/v4/movie/9/posters/a.jpg".into(),
                language: Some("eng".into()),
            }]
        );
    }

    #[test]
    fn series_keeps_the_neutral_background_and_excludes_banners() {
        let body = br#"{"status":"success","data":{"id":9,"artworks":[
            {"id":99,"type":43,"seriesId":9,"image":"https://artworks.thetvdb.com/banners/title.jpg","language":"eng"},
            {"id":98,"type":42,"seriesId":9,"image":"https://artworks.thetvdb.com/banners/view.jpg","includesText":false}
        ]}}"#;
        assert_eq!(
            tvdb(Series, 9, body, TYPES).unwrap(),
            [Asset {
                kind: Kind::Backdrop,
                id: "/banners/view.jpg".into(),
                language: None,
            }]
        );
    }

    fn body(images: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&json!({"status":"success","data":{"id":9,"artworks":images}})).unwrap()
    }

    const IMAGE: &str = "https://artworks.thetvdb.com/banners/first.jpg";

    #[test]
    fn type_table_drives_the_category_and_never_uses_titles_to_guess_it() {
        let body = body(json!([{"id":91,"type":41,"image":IMAGE,"language":"fra"}]));
        let types = br#"{"status":"success","data":[
            {"id":41,"name":"Background","recordType":"movie"}
        ]}"#;
        assert_eq!(
            tvdb(Movie, 9, &body, types).unwrap(),
            [Asset {
                kind: Kind::Backdrop,
                id: "/banners/first.jpg".into(),
                language: Some("fra".into()),
            }]
        );
        let types = br#"{"status":"success","data":[
            {"id":41,"name":"Logo","recordType":"movie","slug":"poster"}
        ]}"#;
        assert!(tvdb(Movie, 9, &body, types).unwrap().is_empty());
    }

    #[test]
    fn failed_incomplete_or_conflicting_type_tables_are_not_usable() {
        let body = body(json!([{"id":91,"type":41,"image":IMAGE,"language":"fra"}]));
        for types in [
            r#"{"status":"failure","data":[]}"#,
            r#"{"status":"success","data":[]}"#,
            r#"{"status":"success","data":[{"id":41,"name":"Poster"}]}"#,
            r#"{"status":"success","data":[{"id":41,"name":"Poster","recordType":"series"}]}"#,
            r#"{"status":"success","data":[{"id":41,"name":"Poster","recordType":"movie"},
                {"id":41,"name":"Background","recordType":"movie"}]}"#,
            r#"{"status":"success","data":[[41,"movie","Poster"]]}"#,
        ] {
            assert_eq!(
                tvdb(Movie, 9, &body, types.as_bytes()),
                Err(Error),
                "{types}"
            );
        }
    }

    #[test]
    fn rejects_the_wrong_media_or_unrelated_artwork() {
        let data = body(json!([{"id":91,"type":41,"image":IMAGE,"language":"eng"}]));
        for (kind, id) in [
            (Movie, 0),
            (Movie, 8),
            (Series, 9),
            (ItemKind::Episode, 9),
            (ItemKind::Season, 9),
        ] {
            assert_eq!(tvdb(kind, id, &data, TYPES), Err(Error));
        }
        for image in [
            json!({"id":91,"type":42,"seriesId":10,"image":IMAGE,"language":"eng"}),
            json!({"id":91,"type":42,"movieId":9,"image":IMAGE,"language":"eng"}),
            json!({"id":91,"type":42,"episodeId":9,"image":IMAGE,"language":"eng"}),
            json!({"id":91,"type":42,"seasonId":9,"image":IMAGE,"language":"eng"}),
            json!({"id":91,"type":42,"peopleId":9,"image":IMAGE,"language":"eng"}),
        ] {
            assert_eq!(tvdb(Series, 9, &body(json!([image])), TYPES), Err(Error));
        }
    }

    #[test]
    fn an_invalid_second_image_never_publishes_the_first() {
        for bad in [
            json!({"id":0,"type":41,"image":IMAGE,"language":"eng"}),
            json!({"id":92,"type":41,"image":IMAGE,"language":"eng"}),
            json!({"id":91,"type":41,"image":IMAGE,"language":"fra"}),
            json!({"id":91,"type":41,"image":"https://artworks.thetvdb.com/banners/second.jpg","language":"eng"}),
            json!({"id":92,"type":41,"thumbnail":IMAGE,"language":"eng"}),
            json!({"id":92,"type":41,"image":"https://artworks.thetvdb.com/banners/second.jpg","language":"en-US"}),
            json!({"id":92,"type":41,"image":"https://artworks.thetvdb.com/banners/second.jpg","includesText":true}),
            json!({"id":92,"type":41,"image":"https://artworks.thetvdb.com/banners/second.jpg","height":0,"language":"eng"}),
        ] {
            let data = body(json!([{"id":91,"type":41,"image":IMAGE,"language":"eng"},bad]));
            assert_eq!(tvdb(Movie, 9, &data, TYPES), Err(Error), "{bad}");
        }
    }

    #[test]
    fn only_safe_https_originals_can_become_asset_paths() {
        let long = format!(
            "https://artworks.thetvdb.com/banners/{}.jpg",
            "a".repeat(500)
        );
        for image in [
            "http://artworks.thetvdb.com/banners/x.jpg",
            "https://artworks.thetvdb.com.example/banners/x.jpg",
            "https://artworks.thetvdb.com@example.org/banners/x.jpg",
            "https://other@artworks.thetvdb.com/banners/x.jpg",
            "https://artworks.thetvdb.com:444/banners/x.jpg",
            "https://artworks.thetvdb.com/banners/x.jpg?foo=bar",
            "https://artworks.thetvdb.com/banners/x.jpg#section",
            "https://artworks.thetvdb.com/banners/../x.jpg",
            "https://artworks.thetvdb.com/banners/%2e%2e/x.jpg",
            "https://artworks.thetvdb.com/banners//x.jpg",
            "https://artworks.thetvdb.com/banners/sub\\x.jpg",
            "https://artworks.thetvdb.com/banners/x.svg",
            "https://artworks.thetvdb.com/other/x.jpg",
            &long,
        ] {
            let data = body(json!([{"id":91,"type":41,"image":image,"language":"eng"}]));
            assert_eq!(tvdb(Movie, 9, &data, TYPES), Err(Error));
        }
    }

    #[test]
    fn envelopes_must_be_successful_bounded_objects_with_named_fields() {
        for data in [
            r#"{"status":"failure","data":{"id":9,"artworks":[]}}"#,
            r#"{"status":"success","data":{"id":8,"id":9,"artworks":[]}}"#,
            r#"{"status":"success","data":{"id":9,"artworks":null}}"#,
            r#"{"status":"success","data":[9,[]]}"#,
            r#"["success",{"id":9,"artworks":[]}]"#,
        ] {
            assert_eq!(tvdb(Movie, 9, data.as_bytes(), TYPES), Err(Error), "{data}");
        }
        let mut oversized = body(json!([]));
        oversized.resize(2 * 1024 * 1024 + 1, b' ');
        assert_eq!(tvdb(Movie, 9, &oversized, TYPES), Err(Error));
        let image = json!({"id":91,"type":41,"image":IMAGE,"language":"eng"});
        let repeated = body(json!(vec![image; 4097]));
        assert_eq!(tvdb(Movie, 9, &repeated, TYPES), Err(Error));
    }
}
