// SPDX-License-Identifier: AGPL-3.0-or-later

//! Translation responses for a single identified item.

use std::collections::BTreeMap;

use gms_store::{catalog::ItemKind, metadata::Field};
use serde::Deserialize;
use serde_json::value::RawValue;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Text {
    pub(super) field: Field,
    pub(super) language: String,
    pub(super) value: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Error;

// Decode the original JSON at each object boundary. Derived structs also
// accept positional arrays, and a Value would silently collapse duplicate keys.
fn object<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, Error> {
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(Error);
    }
    serde_json::from_slice(bytes).map_err(|_| Error)
}

fn letters(code: &str, length: usize) -> bool {
    code.len() == length && code.bytes().all(|b| b.is_ascii_alphabetic())
}

fn texts(
    language: &str,
    title: Option<String>,
    overview: Option<String>,
    tagline: Option<String>,
) -> Result<Vec<Text>, Error> {
    let mut rows = Vec::new();
    for (field, value) in [
        (Field::Title, title),
        (Field::Overview, overview),
        (Field::Tagline, tagline),
    ] {
        let Some(value) = value else { continue };
        if value.len() > 65_536 || value.contains('\0') {
            return Err(Error);
        }
        if !value.trim().is_empty() {
            rows.push(Text {
                field,
                language: language.to_owned(),
                value,
            });
        }
    }
    Ok(rows)
}

#[derive(Deserialize)]
struct Tmdb<'a> {
    id: i32,
    #[serde(borrow)]
    translations: Vec<&'a RawValue>,
    success: Option<bool>,
    status_code: Option<i32>,
}

#[derive(Deserialize)]
struct Region<'a> {
    iso_639_1: String,
    iso_3166_1: String,
    #[serde(borrow)]
    data: &'a RawValue,
}

#[derive(Deserialize)]
struct TmdbData {
    title: Option<String>,
    name: Option<String>,
    overview: Option<String>,
    tagline: Option<String>,
}

pub(super) fn tmdb(kind: ItemKind, expected_id: i32, body: &[u8]) -> Result<Vec<Text>, Error> {
    let response: Tmdb<'_> = object(body)?;
    if expected_id <= 0
        || response.id != expected_id
        || response.success == Some(false)
        || response.status_code.is_some()
    {
        return Err(Error);
    }
    let mut values = BTreeMap::new();
    for raw in response.translations {
        let region: Region<'_> = object(raw.get().as_bytes())?;
        if !letters(&region.iso_639_1, 2) || !letters(&region.iso_3166_1, 2) {
            return Err(Error);
        }
        let base = region.iso_639_1.to_ascii_lowercase();
        let tag = format!("{base}-{}", region.iso_3166_1.to_ascii_lowercase());
        let data: TmdbData = object(region.data.get().as_bytes())?;
        let (title, tagline) = match kind {
            ItemKind::Movie => (data.title, data.tagline),
            ItemKind::Series => (data.name, data.tagline),
            ItemKind::Season | ItemKind::Episode => (data.name, None),
        };
        for row in texts(&tag, title, data.overview, tagline)? {
            // A regional disagreement permanently disqualifies only this
            // field's language-wide fallback within the current response.
            let shared = values
                .entry((base.clone(), row.field))
                .or_insert_with(|| Some(row.value.clone()));
            if shared.as_ref() != Some(&row.value) {
                *shared = None;
            }
            let exact = values.entry((row.language, row.field)).or_insert(None);
            if exact
                .as_ref()
                .is_some_and(|previous| previous != &row.value)
            {
                return Err(Error);
            }
            *exact = Some(row.value);
        }
    }
    Ok(values
        .into_iter()
        .filter_map(|((language, field), value)| {
            Some(Text {
                field,
                language,
                value: value?,
            })
        })
        .collect())
}

#[derive(Deserialize)]
struct Tvdb<'a> {
    status: String,
    #[serde(borrow)]
    data: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Language {
    id: String,
    short_code: Option<String>,
}

/// Map the requested base language using this server's /v4/languages list.
/// Reject disagreement in either direction for the requested mapping.
pub(super) fn tvdb_language(language: &str, body: &[u8]) -> Result<String, Error> {
    let response: Tvdb<'_> = object(body)?;
    if response.status != "success" || !(letters(language, 2) || letters(language, 3)) {
        return Err(Error);
    }
    let rows: Vec<&RawValue> = serde_json::from_str(response.data.get()).map_err(|_| Error)?;
    let mut matched = None;
    let mut codes = BTreeMap::new();
    for row in rows {
        let value: Language = object(row.get().as_bytes())?;
        let code = value.short_code.unwrap_or_default().to_ascii_lowercase();
        let id = value.id.to_ascii_lowercase();
        let same = id.eq_ignore_ascii_case(language) || code.eq_ignore_ascii_case(language);
        if same {
            if !letters(&id, 3) || matched.as_ref().is_some_and(|prior| prior != &id) {
                return Err(Error);
            }
            matched = Some(id.clone());
        }
        let slot = codes.entry(id).or_insert_with(|| Some(code.clone()));
        if slot.as_ref() != Some(&code) {
            *slot = None;
        }
    }
    matched.filter(|id| codes[id].is_some()).ok_or(Error)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TvdbData {
    language: String,
    name: Option<String>,
    overview: Option<String>,
    tagline: Option<String>,
    // Missing flags are allowed. Never use the aliases list as a name.
    #[serde(default)]
    is_alias: bool,
}

/// TheTVDB v4 Translation carries no documented media ID. The caller binds
/// the item to the request path and supplies the id/shortCode from /languages.
pub(super) fn tvdb(
    kind: ItemKind,
    expected_id: i32,
    provider_language: &str,
    language: &str,
    body: &[u8],
) -> Result<Vec<Text>, Error> {
    if expected_id <= 0
        || kind == ItemKind::Season
        || !letters(provider_language, 3)
        || !(letters(language, 2) || language.eq_ignore_ascii_case(provider_language))
    {
        return Err(Error);
    }
    let response: Tvdb<'_> = object(body)?;
    if response.status != "success" {
        return Err(Error);
    }
    let data: TvdbData = object(response.data.get().as_bytes())?;
    if data.language != provider_language {
        return Err(Error);
    }
    texts(
        &language.to_ascii_lowercase(),
        data.name.filter(|_| !data.is_alias),
        data.overview,
        data.tagline.filter(|_| kind == ItemKind::Movie),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tvdb_language_requires_one_unambiguous_route_code() {
        let rows = br#"{"status":"success","data":[{"id":"eng","shortCode":"en"},{"id":"deu","shortCode":"de"}]}"#;
        assert_eq!(tvdb_language("DE", rows).as_deref(), Ok("deu"));
        assert_eq!(tvdb_language("deu", rows).as_deref(), Ok("deu"));
        for invalid in ["", "hi", "../", "de-CH", "de/"] {
            assert_eq!(tvdb_language(invalid, rows), Err(Error));
        }
        for invalid in [
            r#"{"status":"success","data":[{"id":"deu","shortCode":"de"},{"id":"ger","shortCode":"de"}]}"#,
            r#"{"status":"success","data":[{"id":"deu","shortCode":"de"},{"id":"deu","shortCode":"fr"}]}"#,
            r#"{"status":"success","data":[{"id":"../","shortCode":"de"}]}"#,
            r#"{"status":"failure","data":[{"id":"deu","shortCode":"de"}]}"#,
            r#"{"status":"success","data":[["deu","de"]]}"#,
        ] {
            assert_eq!(tvdb_language("de", invalid.as_bytes()), Err(Error));
        }
    }

    fn text(language: &str, field: Field, value: &str) -> Text {
        Text {
            field,
            language: language.into(),
            value: value.into(),
        }
    }

    // TMDB v3 /movie/{movie_id}/translations, synthetic multilingual response.
    // https://developer.themoviedb.org/openapi/tmdb-api.json
    #[test]
    fn regional_variants_share_only_unambiguous_fields() {
        let body = br#"{"id":42,"translations":[
            {"iso_639_1":"en","iso_3166_1":"US","name":"English",
             "data":{"title":"The Harbor","overview":"A coastal walk."}},
            {"iso_639_1":"en","iso_3166_1":"GB","name":"English",
             "data":{"title":"The Harbour","overview":"A coastal walk."}}
        ]}"#;
        assert_eq!(
            tmdb(ItemKind::Movie, 42, body).unwrap(),
            [
                text("en", Field::Overview, "A coastal walk."),
                text("en-gb", Field::Title, "The Harbour"),
                text("en-gb", Field::Overview, "A coastal walk."),
                text("en-us", Field::Title, "The Harbor"),
                text("en-us", Field::Overview, "A coastal walk."),
            ]
        );
    }

    #[test]
    fn tmdb_uses_titles_from_the_right_kind_and_never_the_language_label() {
        let body = br#"{"id":42,"translations":[
            {"iso_639_1":"de","iso_3166_1":"CH","name":"Deutsch","data":{
              "title":"Film","name":"TV","tagline":"Intro","overview":"  "}},
            {"iso_639_1":"fr","iso_3166_1":"CH","name":"French","data":{
              "title":null,"overview":null}}
        ]}"#;
        for (kind, title, tagline) in [
            (ItemKind::Movie, "Film", true),
            (ItemKind::Series, "TV", true),
            (ItemKind::Season, "TV", false),
            (ItemKind::Episode, "TV", false),
        ] {
            let rows = tmdb(kind, 42, body).unwrap();
            assert_eq!(rows.len(), if tagline { 4 } else { 2 }, "{kind:?}");
            for language in ["de", "de-ch"] {
                assert!(rows.contains(&text(language, Field::Title, title)));
                if tagline {
                    assert!(rows.contains(&text(language, Field::Tagline, "Intro")));
                }
            }
        }
    }

    #[test]
    fn tmdb_refuses_wrong_ids_and_non_success_responses() {
        for (id, body) in [
            (9, r#"{"id":42,"translations":[]}"#),
            (0, r#"{"id":0,"translations":[]}"#),
            (9, r#"{"id":9,"success":false,"translations":[]}"#),
            (9, r#"{"status_code":34,"status_message":"No entry"}"#),
            (9, r#"{"id":8,"id":9,"translations":[]}"#),
            (9, r#"{"id":9,"translations":{}}"#),
            (9, r#"{"id":9,"status_code":34,"translations":[]}"#),
            (9, r#"[9,[],true,null]"#),
        ] {
            assert_eq!(
                tmdb(ItemKind::Series, id, body.as_bytes()),
                Err(Error),
                "{body}"
            );
        }
    }

    #[test]
    fn malformed_translation_invalidates_the_entire_tmdb_list() {
        for bad in [
            r#"{"iso_639_1":"en","iso_3166_1":"US","data":{"title":"Other"}}"#,
            r#"{"iso_639_1":"eng","iso_3166_1":"US","data":{}}"#,
            r#"{"iso_639_1":"en","iso_3166_1":"U_","data":{}}"#,
            r#"{"iso_639_1":"en","iso_3166_1":"US","data":{"title":"A","title":"B"}}"#,
            r#"{"iso_639_1":"en","iso_3166_1":"US","data":{"overview":"x\u0000"}}"#,
            r#"{"iso_639_1":"en","iso_3166_1":"US","data":[null,null,"text",null]}"#,
            r#"["en","US",{"title":"Test"}]"#,
        ] {
            let body = format!(
                r#"{{"id":5,"translations":[
                {{"iso_639_1":"en","iso_3166_1":"US","data":{{"title":"Test"}}}},
                {bad}]}}"#
            );
            assert_eq!(
                tmdb(ItemKind::Movie, 5, body.as_bytes()),
                Err(Error),
                "{bad}"
            );
        }
    }

    #[test]
    fn repeated_identical_values_are_idempotent() {
        let body = br#"{"id":5,"translations":[
            {"iso_639_1":"en","iso_3166_1":"US","data":{"overview":"Test"}},
            {"iso_639_1":"en","iso_3166_1":"US","data":{"overview":"Test"}}
        ]}"#;
        assert_eq!(
            tmdb(ItemKind::Episode, 5, body).unwrap(),
            [
                text("en", Field::Overview, "Test"),
                text("en-us", Field::Overview, "Test"),
            ]
        );
    }

    // TheTVDB v4 /{movies,series,episodes}/{id}/translations/{language}.
    // https://raw.githubusercontent.com/thetvdb/v4-api/main/docs/swagger.yml
    const TVDB: &[u8] = br#"{"status":"success","data":{
        "language":"eng","name":"A Walk","overview":"First day.","tagline":"Begin.",
        "aliases":["Other"],"isAlias":false,"isPrimary":true
    }}"#;

    #[test]
    fn tvdb_uses_the_mapped_language_and_movie_only_tagline() {
        assert_eq!(
            tvdb(ItemKind::Movie, 8, "eng", "en", TVDB).unwrap(),
            [
                text("en", Field::Title, "A Walk"),
                text("en", Field::Overview, "First day."),
                text("en", Field::Tagline, "Begin."),
            ]
        );
        for kind in [ItemKind::Series, ItemKind::Episode] {
            assert_eq!(
                tvdb(kind, 8, "eng", "eng", TVDB).unwrap(),
                [
                    text("eng", Field::Title, "A Walk"),
                    text("eng", Field::Overview, "First day."),
                ]
            );
        }
    }

    #[test]
    fn tvdb_rejects_mismatched_paths_and_language_codes() {
        for (kind, id, provider, language) in [
            (ItemKind::Movie, 0, "eng", "en"),
            (ItemKind::Series, 8, "fra", "fr"),
            (ItemKind::Episode, 8, "eng", "fra"),
            (ItemKind::Series, 8, "eng", "en-US"),
            (ItemKind::Season, 8, "eng", "en"),
        ] {
            assert_eq!(
                tvdb(kind, id, provider, language, TVDB),
                Err(Error),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn tvdb_rejects_failures_and_positional_or_ambiguous_data() {
        for body in [
            r#"{"status":"failure","data":{"language":"eng","name":"Title","isAlias":false}}"#,
            r#"{"status":"success","data":{"language":"fra","language":"eng","isAlias":false}}"#,
            r#"{"status":"success","data":{"name":"Title"}}"#,
            r#"{"status":"success","data":["eng","Title",null,null,false]}"#,
            r#"["success",{"language":"eng","name":"Title","isAlias":false}]"#,
        ] {
            assert_eq!(
                tvdb(ItemKind::Series, 8, "eng", "en", body.as_bytes()),
                Err(Error),
                "{body}"
            );
        }
    }

    #[test]
    fn tvdb_never_promotes_aliases_to_primary_titles() {
        let body = br#"{"status":"success","data":{
            "language":"eng","isAlias":true,"name":"Other","overview":"First day."
        }}"#;
        assert_eq!(
            tvdb(ItemKind::Episode, 8, "eng", "en", body).unwrap(),
            [text("en", Field::Overview, "First day.")]
        );
    }

    #[test]
    fn tvdb_can_supply_a_name_without_an_alias_flag() {
        let body = br#"{"status":"success","data":{"language":"eng","name":"A Walk"}}"#;
        assert_eq!(
            tvdb(ItemKind::Series, 8, "eng", "en", body).unwrap(),
            [text("en", Field::Title, "A Walk")]
        );
    }

    #[test]
    fn tvdb_rejects_text_that_cannot_be_stored() {
        let value = "x".repeat(65_537);
        let body = format!(
            r#"{{"status":"success","data":{{
            "language":"eng","name":"Title","overview":"{value}","isAlias":false
        }}}}"#
        );
        assert_eq!(
            tvdb(ItemKind::Series, 8, "eng", "en", body.as_bytes()),
            Err(Error)
        );
    }
}
