// SPDX-License-Identifier: AGPL-3.0-or-later

//! Decode image references without retaining provider-supplied origins.
//! Keep primary posters and standard backdrops for movies and TV series.
//! Other categories, such as logos and season posters, do not become assets.

use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU32,
};

use gms_store::{artwork::Kind, catalog::ItemKind};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

const MAX_BODY: usize = 2 * 1024 * 1024;
pub(super) const MAX_IMAGES: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Asset {
    pub(super) kind: Kind,
    pub(super) id: String,
    pub(super) language: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Error;

pub(super) fn object<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, Error> {
    // Parse the original object at both levels to reject duplicate fields
    // and positional arrays without exposing deserializer errors.
    if bytes.len() > MAX_BODY || !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(Error);
    }
    serde_json::from_slice(bytes).map_err(|_| Error)
}

// Provider order is significant. One path must have a single language,
// image kind and provider image ID even when a row is repeated.
#[derive(Default)]
struct Assets {
    ordered: Vec<Asset>,
    paths: HashMap<String, (usize, Option<u64>)>,
    fanart_ids: HashSet<u64>,
}

impl Assets {
    fn add(
        &mut self,
        kind: Kind,
        path: &str,
        prefix: &str,
        language: Option<&str>,
        image: Option<u64>,
    ) -> Result<(), Error> {
        // Check the literal path before URL parsing can normalize slash or
        // dot segments. Keep only the original full-size JPEG filename.
        let name = path
            .strip_prefix(prefix)
            .and_then(|s| s.strip_suffix(".jpg"))
            .ok_or(Error)?;
        if path.len() > 512
            || name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error);
        }
        let language = match language {
            Some(code) if code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()) => {
                Some(code.to_ascii_lowercase())
            }
            Some(_) => return Err(Error),
            None => None,
        };
        if let Some(&(index, previous)) = self.paths.get(path) {
            let found = &self.ordered[index];
            if previous != image || found.kind != kind || found.language != language {
                return Err(Error);
            }
            return Ok(());
        }
        if image.is_some_and(|id| !self.fanart_ids.insert(id)) {
            return Err(Error);
        }
        self.paths
            .insert(path.to_owned(), (self.ordered.len(), image));
        self.ordered.push(Asset {
            kind,
            id: path.to_owned(),
            language,
        });
        Ok(())
    }
}

#[derive(Deserialize)]
struct Tmdb<'a> {
    id: i32,
    #[serde(borrow)]
    posters: Vec<&'a RawValue>,
    #[serde(borrow)]
    backdrops: Vec<&'a RawValue>,
    success: Option<bool>,
    status_code: Option<i32>,
}

#[derive(Deserialize)]
struct TmdbImage {
    file_path: String,
    #[serde(deserialize_with = "Option::deserialize")]
    iso_639_1: Option<String>,
    #[serde(rename = "width")]
    _width: Option<NonZeroU32>,
    #[serde(rename = "height")]
    _height: Option<NonZeroU32>,
}

/// TMDB movie and TV series images use the same schema. The caller must
/// select the corresponding endpoint before passing the response here.
pub(super) fn tmdb(kind: ItemKind, expected_id: i32, body: &[u8]) -> Result<Vec<Asset>, Error> {
    let response: Tmdb<'_> = object(body)?;
    if !matches!(kind, ItemKind::Movie | ItemKind::Series)
        || expected_id <= 0
        || response.id != expected_id
        || response.success == Some(false)
        || response.status_code.is_some()
        || response.posters.len() + response.backdrops.len() > MAX_IMAGES
    {
        return Err(Error);
    }
    let mut assets = Assets::default();
    for (kind, rows) in [
        (Kind::Primary, response.posters),
        (Kind::Backdrop, response.backdrops),
    ] {
        for raw in rows {
            let row: TmdbImage = object(raw.get().as_bytes())?;
            assets.add(kind, &row.file_path, "/", row.iso_639_1.as_deref(), None)?;
        }
    }
    Ok(assets.ordered)
}

// Fanart.tv omits missing categories. A present category must be an array,
// so keep absence distinct from an explicit null or an empty array.
fn category<'de, D: Deserializer<'de>>(input: D) -> Result<Option<Vec<&'de RawValue>>, D::Error> {
    Vec::deserialize(input).map(Some)
}

#[derive(Deserialize)]
struct Fanart<'a> {
    tmdb_id: Option<String>,
    thetvdb_id: Option<String>,
    #[serde(default, borrow, deserialize_with = "category")]
    movieposter: Option<Vec<&'a RawValue>>,
    #[serde(default, borrow, deserialize_with = "category")]
    moviebackground: Option<Vec<&'a RawValue>>,
    #[serde(default, borrow, deserialize_with = "category")]
    tvposter: Option<Vec<&'a RawValue>>,
    #[serde(default, borrow, deserialize_with = "category")]
    showbackground: Option<Vec<&'a RawValue>>,
    status: Option<String>,
    error_message: Option<String>,
}

#[derive(Deserialize)]
struct FanartImage {
    id: String,
    lang: String,
    url: String,
    // v3.2 adds dimensions as decimal strings. Earlier responses omit them.
    width: Option<String>,
    height: Option<String>,
}

/// The returned ID starts at /fanart/. A caller cannot choose an origin
/// from the provider response, nor can a preview stand in for the original.
pub(super) fn fanart(kind: ItemKind, expected_id: i32, body: &[u8]) -> Result<Vec<Asset>, Error> {
    let data: Fanart<'_> = object(body)?;
    if expected_id <= 0 || data.status.is_some() || data.error_message.is_some() {
        return Err(Error);
    }
    let (id, group, posters, backgrounds) = match kind {
        ItemKind::Movie
            if data.thetvdb_id.is_none()
                && data.tvposter.is_none()
                && data.showbackground.is_none() =>
        {
            (
                data.tmdb_id,
                "movies",
                ("movieposter", data.movieposter),
                ("moviebackground", data.moviebackground),
            )
        }
        ItemKind::Series
            if data.tmdb_id.is_none()
                && data.movieposter.is_none()
                && data.moviebackground.is_none() =>
        {
            (
                data.thetvdb_id,
                "tv",
                ("tvposter", data.tvposter),
                ("showbackground", data.showbackground),
            )
        }
        _ => return Err(Error),
    };
    if id.ok_or(Error)? != expected_id.to_string()
        || posters.1.as_ref().map_or(0, Vec::len) + backgrounds.1.as_ref().map_or(0, Vec::len)
            > MAX_IMAGES
    {
        return Err(Error);
    }
    let mut assets = Assets::default();
    for (kind, (category, rows)) in [(Kind::Primary, posters), (Kind::Backdrop, backgrounds)] {
        let prefix = format!("/fanart/{group}/{expected_id}/{category}/");
        for raw in rows.into_iter().flatten() {
            let row: FanartImage = object(raw.get().as_bytes())?;
            for value in [row.width, row.height].into_iter().flatten() {
                value.parse::<NonZeroU32>().map_err(|_| Error)?;
            }
            let image: u64 = row.id.parse().map_err(|_| Error)?;
            if image == 0 || row.id != image.to_string() {
                return Err(Error);
            }
            let path = row
                .url
                .strip_prefix("https://assets.fanart.tv")
                .ok_or(Error)?;
            let language = (row.lang != "00").then_some(row.lang.as_str());
            assets.add(kind, path, &prefix, language, Some(image))?;
        }
    }
    Ok(assets.ordered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ItemKind::{Movie, Series};
    use Kind::{Backdrop, Primary};
    use serde_json::json;

    fn asset(kind: Kind, id: &str, language: Option<&str>) -> Asset {
        Asset {
            kind,
            id: id.into(),
            language: language.map(str::to_owned),
        }
    }

    // TMDB v3 /movie/{id}/images and /tv/{id}/images.
    // https://developer.themoviedb.org/reference/movie-images
    // https://developer.themoviedb.org/reference/tv-series-images
    // https://developer.themoviedb.org/docs/image-languages
    #[test]
    fn tmdb_keeps_poster_order_and_neutral_backdrops_but_not_logos() {
        let body = br#"{"id":42,"posters":[
            {"file_path":"/West.jpg","iso_639_1":"FR","width":1000,"height":1500},
            {"file_path":"/West.jpg","iso_639_1":"fr"},
            {"file_path":"/East.jpg","iso_639_1":"en"}
        ],"backdrops":[{"file_path":"/Clouds.jpg","iso_639_1":null}],
        "logos":[{"file_path":"/Badge.svg","iso_639_1":null}]}"#;
        for kind in [Movie, Series] {
            assert_eq!(
                tmdb(kind, 42, body).unwrap(),
                [
                    asset(Primary, "/West.jpg", Some("fr")),
                    asset(Primary, "/East.jpg", Some("en")),
                    asset(Backdrop, "/Clouds.jpg", None),
                ]
            );
        }
    }

    // Fanart.tv API v3 movie responses use TMDB IDs, TV uses TheTVDB.
    // https://api.fanart.tv/ and https://fanart.tv/api-docs/api-v3/
    // https://wiki.fanart.tv/ImageTypes/Movies/movieposter/
    // https://wiki.fanart.tv/ImageTypes/Movies/moviebackground/
    // https://wiki.fanart.tv/ImageTypes/TV/tvposter/
    // https://wiki.fanart.tv/ImageTypes/TV/showbackground/
    #[test]
    fn fanart_keeps_only_the_full_size_path_and_uses_the_matching_id_namespace() {
        let film=br#"{"tmdb_id":"42","movieposter":[
            {"id":"1","url":"https://assets.fanart.tv/fanart/movies/42/movieposter/west-1.jpg","lang":"fr"}
        ],"moviebackground":[
            {"id":"2","url":"https://assets.fanart.tv/fanart/movies/42/moviebackground/sea.jpg","lang":"00","width":"1920","height":"1080"}
        ]}"#;
        assert_eq!(
            fanart(Movie, 42, film).unwrap(),
            [
                asset(
                    Primary,
                    "/fanart/movies/42/movieposter/west-1.jpg",
                    Some("fr")
                ),
                asset(Backdrop, "/fanart/movies/42/moviebackground/sea.jpg", None),
            ]
        );
        let show=br#"{"thetvdb_id":"84","tvposter":[
            {"id":"3","url":"https://assets.fanart.tv/fanart/tv/84/tvposter/harbor.jpg","lang":"00"}
        ],"showbackground":[
            {"id":"4","url":"https://assets.fanart.tv/fanart/tv/84/showbackground/night.jpg","lang":"de"}
        ],"seasonposter":[{"id":"5","season":"1"}]}"#;
        assert_eq!(
            fanart(Series, 84, show).unwrap(),
            [
                asset(Primary, "/fanart/tv/84/tvposter/harbor.jpg", None),
                asset(
                    Backdrop,
                    "/fanart/tv/84/showbackground/night.jpg",
                    Some("de")
                ),
            ]
        );
        assert_eq!(fanart(Series, 42, film), Err(Error));
        assert_eq!(fanart(Movie, 84, show), Err(Error));
    }

    #[test]
    fn incomplete_error_and_wrong_item_responses_do_not_produce_candidates() {
        for invalid in [
            r#"{"id":43,"posters":[],"backdrops":[]}"#,
            r#"{"id":42,"id":42,"posters":[],"backdrops":[]}"#,
            r#"{"id":42,"posters":[],"backdrops":[],"success":false}"#,
            r#"{"id":42,"posters":[],"backdrops":[],"status_code":34}"#,
            r#"{"id":42,"posters":null,"backdrops":[]}"#,
            r#"{"id":42,"posters":[],"backdrops":["#,
            r#"{"id":42,"posters":[["/a.jpg",null]],"backdrops":[]}"#,
            r#"{"id":42,"posters":[{"file_path":"/a.jpg"}],"backdrops":[]}"#,
            r#"{"id":42,"posters":[{"file_path":"/a.jpg","iso_639_1":"en-US"}],"backdrops":[]}"#,
            r#"{"id":42,"posters":[{"file_path":"/a.jpg","iso_639_1":"00"}],"backdrops":[]}"#,
            r#"{"id":42,"posters":[{"file_path":"/a.jpg","iso_639_1":null,"width":0}],"backdrops":[]}"#,
            r#"{"id":42,"posters":[{"file_path":"/a.jpg","iso_639_1":null,"iso_639_1":"en"}],"backdrops":[]}"#,
        ] {
            assert_eq!(tmdb(Movie, 42, invalid.as_bytes()), Err(Error), "{invalid}");
        }
        for invalid in [
            r#"{}"#,
            r#"{"tmdb_id":"43"}"#,
            r#"{"tmdb_id":"42","status":"error"}"#,
            r#"{"tmdb_id":"42","thetvdb_id":"42"}"#,
            r#"{"tmdb_id":"42","tvposter":[]}"#,
            r#"{"tmdb_id":"42","movieposter":null}"#,
            r#"{"tmdb_id":"42","movieposter":[],"movieposter":[]}"#,
        ] {
            assert_eq!(
                fanart(Movie, 42, invalid.as_bytes()),
                Err(Error),
                "{invalid}"
            );
        }
        for kind in [ItemKind::Episode, ItemKind::Season] {
            assert_eq!(
                tmdb(kind, 42, br#"{"id":42,"posters":[],"backdrops":[]}"#),
                Err(Error)
            );
            assert_eq!(fanart(kind, 42, br#"{"tmdb_id":"42"}"#), Err(Error));
        }
        assert_eq!(
            tmdb(Movie, 0, br#"{"id":0,"posters":[],"backdrops":[]}"#),
            Err(Error)
        );
        assert_eq!(fanart(Movie, -1, br#"{"tmdb_id":"-1"}"#), Err(Error));
    }

    #[test]
    fn a_bad_path_rejects_the_whole_response_even_after_valid_rows() {
        for path in [
            "https://image.tmdb.org/a.jpg",
            "//host/a.jpg",
            "a.jpg",
            "/.jpg",
            "/a.svg",
            "/a.jpg?x=1",
            "/a.jpg#more",
            "/a/b.jpg",
            "/%2e%2e.jpg",
            r"/a\b.jpg",
        ] {
            let body = json!({"id":42,"posters":[{"file_path":"/good.jpg","iso_639_1":null}],
                "backdrops":[{"file_path":path,"iso_639_1":"en"}]});
            assert_eq!(
                tmdb(Movie, 42, body.to_string().as_bytes()),
                Err(Error),
                "{path}"
            );
        }
        for url in [
            "http://assets.fanart.tv/fanart/movies/42/movieposter/a.jpg",
            "https://assets.fanart.tv.example/fanart/movies/42/movieposter/a.jpg",
            "https://assets.fanart.tv@elsewhere.example/fanart/movies/42/movieposter/a.jpg",
            "https://assets.fanart.tv:444/fanart/movies/42/movieposter/a.jpg",
            "https://assets.fanart.tv/preview/movies/42/movieposter/a.jpg",
            "https://assets.fanart.tv/fanart/movies/43/movieposter/a.jpg",
            "https://assets.fanart.tv/fanart/movies/42/moviebackground/a.jpg",
            "https://assets.fanart.tv/fanart/movies/42/movieposter/a.jpg?token=bad",
            "https://assets.fanart.tv/fanart/movies/42/movieposter/../movieposter/a.jpg",
            "https://assets.fanart.tv/fanart/movies/42/movieposter/%2F.jpg",
            "https://assets.fanart.tv/fanart/movies/42/movieposter/a.webp",
        ] {
            let body = json!({"tmdb_id":"42","movieposter":[{"id":"1","url":url,"lang":"en"}]});
            assert_eq!(
                fanart(Movie, 42, body.to_string().as_bytes()),
                Err(Error),
                "{url}"
            );
        }
    }

    #[test]
    fn contradictory_languages_or_reused_image_ids_cannot_silently_change_a_match() {
        let body = br#"{"id":42,"posters":[
            {"file_path":"/same.jpg","iso_639_1":"de"},{"file_path":"/same.jpg","iso_639_1":"fr"}
        ],"backdrops":[]}"#;
        assert_eq!(tmdb(Movie, 42, body), Err(Error));
        let row = json!({"id":"1","lang":"00","url":"https://assets.fanart.tv/fanart/tv/42/tvposter/test.jpg"});
        let parse = |entry| {
            let response = json!({"thetvdb_id":"42","tvposter":[row,entry]});
            fanart(Series, 42, response.to_string().as_bytes())
        };
        assert_eq!(parse(row.clone()).unwrap().len(), 1);
        for (field, bad) in [
            ("id", json!("0")),
            ("lang", json!("en")),
            ("lang", json!(null)),
            ("lang", json!("123")),
            ("width", json!("0")),
            ("height", json!("bad")),
            (
                "url",
                json!("https://assets.fanart.tv/fanart/tv/42/tvposter/other.jpg"),
            ),
        ] {
            let mut changed = row.clone();
            changed[field] = bad;
            assert_eq!(parse(changed), Err(Error));
        }
    }

    #[test]
    fn bounds_apply_before_deduplication_or_trimming() {
        let mut response = br#"{"tmdb_id":"42","movieposter":[]}"#.to_vec();
        assert_eq!(fanart(Movie, 42, &response).unwrap(), []);
        response.resize(2 * 1024 * 1024 + 1, b' ');
        assert_eq!(fanart(Movie, 42, &response), Err(Error));
        let repeated = vec![json!({"file_path":"/a.jpg","iso_639_1":null}); 4097];
        let body = json!({"id":42,"posters":repeated,"backdrops":[]});
        assert_eq!(tmdb(Movie, 42, body.to_string().as_bytes()), Err(Error));
        for n in [507, 508] {
            let path = format!("/{}.jpg", "a".repeat(n));
            let body =
                json!({"id":42,"backdrops":[],"posters":[{"file_path":path,"iso_639_1":null}]});
            assert_eq!(
                tmdb(Movie, 42, body.to_string().as_bytes()).is_ok(),
                n == 507
            );
        }
    }
}
