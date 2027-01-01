// SPDX-License-Identifier: AGPL-3.0-or-later

//! Filter choices, genres and production years for the current catalog.

use axum::{Json, Router, extract::Path, http::Uri, response::Result as HttpResult, routing::get};
use gms_store::browse::{
    Filter, SortDirection,
    facets::{self, Facets, Year},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use super::{Catalog, ItemPage, id, selection::Selection, unavailable};
use crate::{ApiResult, validation};

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/Items/Filters", get(legacy))
        .route("/Items/Filters2", get(filters))
        .route("/Genres", get(genres))
        .route("/Genres/{genreName}", get(genre))
        .route("/Years", get(years))
        .route("/Years/{year}", get(year))
}

// Each virtual folder has the same ID in a filter, a list and a detail.
// Its name is independent of the requesting user and of the current counts.
fn folder_id(server: Uuid, kind: &str, key: &str) -> Uuid {
    let digest = Sha256::new()
        .chain_update(server.as_bytes())
        .chain_update(kind)
        .chain_update([0])
        .chain_update(key)
        .finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

/// Keep ID and name selections independent. A film can satisfy them
/// through two different genres. Never resolve a name outside the grant.
pub(super) async fn selected_genres(c: &Catalog, ids: &[Uuid]) -> ApiResult<Option<Vec<String>>> {
    if ids.is_empty() {
        return Ok(None);
    }
    let requested: std::collections::HashSet<_> = ids.iter().copied().collect();
    let choices = facets::load(
        &c.pool,
        c.actor,
        &Filter {
            kinds: &["movie", "series"],
            ..Filter::default()
        },
    )
    .await
    .map_err(unavailable)?;
    Ok(Some(
        choices
            .genres
            .into_iter()
            .filter(|g| requested.contains(&folder_id(c.server, "Genre", &g.key)))
            .map(|g| g.name)
            .collect(),
    ))
}

#[derive(Default)]
struct Choices {
    include: Vec<String>,
    exclude: Vec<String>,
    media: Vec<String>,
    counts: bool,
    skip_total: bool,
    starts: Option<String>,
    lower: Option<String>,
    upper: Option<String>,
    descending: bool,
}

impl Choices {
    fn parse(uri: &Uri) -> HttpResult<Self> {
        let mut result = Self::default();
        let query = uri.query().unwrap_or_default();
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            let flag = |name: &str| match value.to_ascii_lowercase().as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => Err(validation::invalid(
                    json!({(name):validation::invalid_value(&value)}),
                )),
            };
            let list = || {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase)
            };
            match key.to_ascii_lowercase().as_str() {
                "includeitemtypes" => result.include.extend(list()),
                "excludeitemtypes" => result.exclude.extend(list()),
                "mediatypes" => result.media.extend(list()),
                "fields" => result.counts |= list().any(|f| f == "itemcounts"),
                "enabletotalrecordcount" => result.skip_total = !flag("enableTotalRecordCount")?,
                "namestartswith" => result.starts = Some(value.to_lowercase()),
                "namestartswithorgreater" => result.lower = Some(value.to_lowercase()),
                "namelessthan" => result.upper = Some(value.to_lowercase()),
                "ismovie" if flag("isMovie")? => {
                    result
                        .exclude
                        .extend(["series".into(), "episode".into(), "season".into()])
                }
                "isseries" if flag("isSeries")? => result.exclude.push("movie".into()),
                _ => {}
            }
        }
        result.descending =
            Selection::parse(query).is_ok_and(|s| s.sort_name == Some(SortDirection::Descending));
        Ok(result)
    }

    fn accepts(&self, name: &str, search: Option<&str>) -> bool {
        let name = name.to_lowercase();
        self.starts.as_ref().is_none_or(|s| name.starts_with(s))
            && self.lower.as_ref().is_none_or(|s| &name >= s)
            && self.upper.as_ref().is_none_or(|s| &name < s)
            && search.is_none_or(|s| name.contains(&s.to_lowercase()))
    }

    async fn load(&self, c: &Catalog) -> HttpResult<Facets> {
        let kinds: Vec<_> = [
            ("movie", "video"),
            ("series", "unknown"),
            ("season", "unknown"),
            ("episode", "video"),
        ]
        .into_iter()
        .filter(|(kind, media)| {
            (self.include.is_empty() || self.include.iter().any(|s| s == kind))
                && !self.exclude.iter().any(|s| s == kind)
                && (self.media.is_empty() || self.media.iter().any(|s| s == media))
        })
        .map(|(kind, _)| kind)
        .collect();
        if kinds.is_empty() {
            return Ok(Facets::default());
        }
        let filter = Filter {
            parent_id: c.parent_id(),
            recursive: c.options.recursive.unwrap_or_default(),
            kinds: &kinds,
            ..Filter::default()
        };
        Ok(facets::load(&c.pool, c.actor, &filter)
            .await
            .map_err(unavailable)?)
    }

    fn page<T>(
        &self,
        c: &Catalog,
        mut rows: Vec<T>,
        total: i64,
        present: impl Fn(T) -> Value,
    ) -> Json<ItemPage> {
        if self.descending {
            rows.reverse();
        }
        let start_index = c.options.start_index;
        let items = rows
            .into_iter()
            .skip(start_index as usize)
            .take(c.options.limit.unwrap_or(u32::MAX) as usize)
            .map(present)
            .collect();
        Json(ItemPage {
            items,
            start_index,
            total_record_count: if self.skip_total { 0 } else { total },
        })
    }
}

async fn legacy(c: Catalog, uri: Uri) -> HttpResult<Json<Value>> {
    // The legacy endpoint enumerates immediate children of a folder.
    let values = if c.parent_id().is_some() {
        Choices::parse(&uri)?.load(&c).await?
    } else {
        Facets::default()
    };
    let genres: Vec<_> = values.genres.into_iter().map(|g| g.name).collect();
    let years: Vec<_> = values.years.into_iter().map(|y| y.year).collect();
    Ok(Json(
        json!({"Genres":genres,"Tags":[],"OfficialRatings":[],"Years":years}),
    ))
}

fn languages(codes: Vec<String>) -> Vec<Value> {
    codes
        .into_iter()
        .map(|code| {
            let name = match code.as_str() {
                "und" => "Undetermined (und)",
                "deu" | "ger" | "de" => "German",
                "eng" | "en" => "English",
                "fra" | "fre" | "fr" => "French",
                "ita" | "it" => "Italian",
                "spa" | "es" => "Spanish",
                _ => &code,
            };
            json!({"Name":name,"Value":code})
        })
        .collect()
}

async fn filters(c: Catalog, uri: Uri) -> HttpResult<Json<Value>> {
    let values = Choices::parse(&uri)?.load(&c).await?;
    let genres: Vec<_> = values
        .genres
        .into_iter()
        .map(|g| {
            json!({
                "Name":g.name,"Id":id(folder_id(c.server,"Genre",&g.key))
            })
        })
        .collect();
    Ok(Json(
        json!({"Genres":genres,"Tags":[],"AudioLanguages":languages(values.audio),
        "SubtitleLanguages":languages(values.subtitles)}),
    ))
}

fn folder(c: &Catalog, kind: &str, name: &str, identity: &str, detail: bool) -> Value {
    let key = id(folder_id(c.server, kind, identity));
    let mut result = json!({
        "Name":name,"Id":key,"ServerId":id(c.server),"Type":kind,"ChannelId":null,
        "ImageTags":{},"BackdropImageTags":[],"ImageBlurHashes":{},
        "LocationType":"FileSystem","MediaType":"Unknown"
    });
    if c.text_fields.sort_name || detail {
        result["SortName"] = json!(if kind == "Year" {
            format!("{name:0>10}")
        } else {
            name.to_lowercase()
        });
    }
    if c.include_user_data() && (detail || kind == "Year") {
        result["UserData"] = json!({"Key":format!("{kind}-{name}"),"ItemId":key,
            "Played":false,"IsFavorite":false,"PlayCount":0,"PlaybackPositionTicks":0});
    }
    if detail {
        result["CanDelete"] = json!(false);
        result["CanDownload"] = json!(false);
        result["ParentId"] = Value::Null;
        result["ProviderIds"] = json!({});
    }
    result
}

fn counts(result: &mut Value, movies: i64, series: i64, episodes: i64) {
    result["ChildCount"] = json!(movies + series + episodes);
    result["MovieCount"] = json!(movies);
    result["SeriesCount"] = json!(series);
    result["EpisodeCount"] = json!(episodes);
    for field in [
        "ProgramCount",
        "TrailerCount",
        "SongCount",
        "AlbumCount",
        "ArtistCount",
        "MusicVideoCount",
    ] {
        result[field] = json!(0);
    }
}

async fn genres(c: Catalog, uri: Uri) -> HttpResult<Json<ItemPage>> {
    let options = Choices::parse(&uri)?;
    let mut genres = options.load(&c).await?.genres;
    genres.retain(|g| {
        c.options.is_favorite != Some(true)
            && options.accepts(&g.name, c.options.search_term.as_deref())
    });
    let total = genres.len() as i64;
    Ok(options.page(&c, genres, total, |g| {
        let mut item = folder(&c, "Genre", &g.name, &g.key, false);
        if options.counts || !options.include.is_empty() {
            counts(&mut item, g.movies, g.series, 0);
        }
        item
    }))
}

async fn genre(c: Catalog, Path(name): Path<String>) -> HttpResult<Json<Value>> {
    let g = facets::genre(&c.pool, c.actor, name)
        .await
        .map_err(unavailable)?;
    let mut item = folder(&c, "Genre", &g.name, &g.key, true);
    counts(&mut item, g.movies, g.series, 0);
    Ok(Json(item))
}

async fn years(c: Catalog, uri: Uri) -> HttpResult<Json<ItemPage>> {
    let options = Choices::parse(&uri)?;
    let values = options.load(&c).await?;
    Ok(options.page(&c, values.years, values.total, |y| {
        let name = y.year.to_string();
        folder(&c, "Year", &name, &name, false)
    }))
}

async fn year(c: Catalog, Path(raw): Path<String>) -> HttpResult<Json<Value>> {
    let year = raw
        .parse::<i32>()
        .map_err(|_| validation::invalid(json!({"year":validation::invalid_value(&raw)})))?;
    let y = Choices::default()
        .load(&c)
        .await?
        .years
        .into_iter()
        .find(|y| y.year == year)
        .unwrap_or(Year {
            year,
            movies: 0,
            series: 0,
            episodes: 0,
        });
    let name = year.to_string();
    let mut item = folder(&c, "Year", &name, &name, true);
    counts(&mut item, y.movies, y.series, y.episodes);
    Ok(Json(item))
}
