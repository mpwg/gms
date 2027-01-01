// SPDX-License-Identifier: AGPL-3.0-or-later

//! #51 and #9 T3. Localized GMS catalog data via the Jellyfin 12.4.0
//! GetItems, GetItem, GetSearchHints and GetEpisodes response fields.
//! https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json
//! All provider values are synthetic. No external service participates.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use gms_store::{
    accounts,
    catalog::{self, Item},
    metadata::{
        self, Field,
        Field::{OriginalTitle, Overview, Tagline, Title},
        Provider,
        Provider::{Tmdb, Tvdb},
        Translation,
    },
    sessions::{self, Device, Login},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const LIST: &str = "/Items?Fields=Overview,OriginalTitle,Taglines";

fn text<'a>(language: &'a str, field: Field, value: &'a str) -> Translation<'a> {
    Translation {
        language,
        field,
        value,
    }
}

struct Library<'a> {
    pool: &'a PgPool,
    app: Router,
    admin: Uuid,
    id: Uuid,
}

impl<'a> Library<'a> {
    async fn new(pool: &'a PgPool, kind: &str) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let admin = accounts::setup_admin(pool, "Robin", "fixture".into())
            .await
            .unwrap();
        let id =
            sqlx::query_scalar("INSERT INTO libraries(kind,name) VALUES ($1,'Test') RETURNING id")
                .bind(kind)
                .fetch_one(pool)
                .await
                .unwrap();
        metadata::configure(pool, admin, id, "de", &["en"], &[Tmdb, Tvdb])
            .await
            .unwrap();
        Self {
            pool,
            app,
            admin,
            id,
        }
    }

    async fn viewer(&self, name: &str, language: Option<&str>) -> Viewer {
        let user = accounts::create_user(self.pool, self.admin, name, "fixture".into())
            .await
            .unwrap();
        accounts::set_grant(self.pool, self.admin, user, self.id, true)
            .await
            .unwrap();
        metadata::set_language(self.pool, user, language)
            .await
            .unwrap();
        let login = sessions::authenticate(
            self.pool,
            name,
            "fixture".into(),
            Device {
                id: name,
                name: "Tablet",
            },
        )
        .await
        .unwrap();
        Viewer {
            app: self.app.clone(),
            login,
        }
    }

    async fn item(&self, kind: Item, name: &str) -> Uuid {
        let mut db = self.pool.acquire().await.unwrap();
        let id = catalog::create_item(&mut db, self.id, kind, name)
            .await
            .unwrap();
        if matches!(kind, Item::Movie | Item::Episode { .. }) {
            let root = catalog::register_root(&mut db, self.id, "/fixture")
                .await
                .unwrap();
            let edition = catalog::edition(&mut db, id, "Original").await.unwrap();
            let file = Uuid::new_v4();
            catalog::save_file(&mut db, self.id, root, file, &format!("{id}.mkv"))
                .await
                .unwrap();
            catalog::link_file(&mut db, edition, file).await.unwrap();
        }
        id
    }

    async fn ingest(&self, item: Uuid, provider: Provider, entries: &[Translation<'_>]) {
        metadata::ingest(self.pool, self.admin, item, provider, entries)
            .await
            .unwrap();
    }
}

struct Viewer {
    app: Router,
    login: Login,
}

impl Viewer {
    async fn request(&self, path: &str, status: StatusCode) -> Value {
        let request = Request::get(path)
            .header(
                header::AUTHORIZATION,
                format!(r#"MediaBrowser Token="{}""#, self.login.token),
            )
            .body(Body::empty())
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), status, "GET {path}");
        let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn get(&self, path: &str) -> Value {
        self.request(path, StatusCode::OK).await
    }

    async fn detail(&self, id: Uuid) -> Value {
        let item = self.get(&format!("/Items/{id}")).await;
        assert_eq!(item["Id"], id.simple().to_string());
        item
    }

    async fn assert_pages(&self, expected: [(Uuid, &str); 2]) {
        for (start, (id, name)) in expected.into_iter().enumerate() {
            let page = self
                .get(&format!(
                    "{LIST}&SortBy=SortName&SortOrder=Ascending&StartIndex={start}&Limit=1"
                ))
                .await;
            assert_eq!(page["TotalRecordCount"], 2);
            assert_eq!(page["StartIndex"], start);
            assert_eq!(page["Items"].as_array().unwrap().len(), 1);
            assert_eq!(page["Items"][0]["Id"], id.simple().to_string());
            assert_eq!(page["Items"][0]["Name"], name);
        }
    }

    async fn assert_search(&self, term: &str, expected: Option<Uuid>) {
        for (path, key) in [
            (format!("{LIST}&SearchTerm={term}"), "Items"),
            (format!("/Search/Hints?SearchTerm={term}"), "SearchHints"),
        ] {
            let result = self.get(&path).await;
            let count = usize::from(expected.is_some());
            assert_eq!(result["TotalRecordCount"], count, "{path}");
            assert_eq!(result[key].as_array().unwrap().len(), count, "{path}");
            if let Some(id) = expected {
                assert_eq!(result[key][0]["Id"], id.simple().to_string());
                assert_eq!(result[key][0]["Name"], term);
            }
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t1_preferred_language_precedes_provider_rank_for_each_field(pool: PgPool) {
    let library = Library::new(&pool, "movies").await;
    let french = library.viewer("Camille", Some("fr")).await;
    let movie = library.item(Item::Movie, "Base").await;
    library
        .ingest(
            movie,
            Tmdb,
            &[
                text("fr", Title, "Le phare"),
                text("en", Overview, "A light in the fog."),
                text("en", OriginalTitle, "Beacon"),
            ],
        )
        .await;
    library
        .ingest(
            movie,
            Tvdb,
            &[
                text("fr", Title, "La lumière"),
                text("fr", Overview, "Un feu dans le brouillard."),
                text("fr", Tagline, "Au large."),
            ],
        )
        .await;

    let page = french.get(LIST).await;
    assert_eq!(page["TotalRecordCount"], 1);
    assert_eq!(page["Items"].as_array().unwrap().len(), 1);
    let detail = french.detail(movie).await;
    for item in [&page["Items"][0], &detail] {
        assert_eq!(item["Id"], movie.simple().to_string());
        assert_eq!(item["Name"], "Le phare");
        assert_eq!(item["Overview"], "Un feu dans le brouillard.");
        assert_eq!(item["OriginalTitle"], "Beacon");
        assert_eq!(item["Taglines"], json!(["Au large."]));
    }
    let standard = french.get("/Items").await;
    let selected = french.get("/Items?fields=Overview&Fields=Taglines").await;
    assert_eq!(standard["Items"][0]["Name"], "Le phare");
    for key in ["OriginalTitle", "Overview", "Taglines"] {
        assert!(standard["Items"][0].get(key).is_none());
    }
    assert_eq!(selected["Items"][0]["Taglines"], json!(["Au large."]));
    assert_eq!(selected["Items"][0]["Overview"], detail["Overview"]);
    assert!(selected["Items"][0].get("OriginalTitle").is_none());
    let hints = french.get("/Search/Hints?SearchTerm=phare").await;
    assert_eq!(hints["TotalRecordCount"], 1);
    let hint = &hints["SearchHints"][0];
    assert_eq!(hint["Name"], "Le phare");
    assert_eq!(hint["Id"], movie.simple().to_string());
    for key in ["Overview", "OriginalTitle", "Taglines"] {
        assert!(hint.get(key).is_none());
    }
    assert_eq!(
        french.get("/Search/Hints?SearchTerm=brouillard").await["TotalRecordCount"],
        0
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t2_library_default_replaces_english_fallback_as_soon_as_german_arrives(pool: PgPool) {
    let library = Library::new(&pool, "movies").await;
    let viewer = library.viewer("Kim", None).await;
    let movie = library.item(Item::Movie, "Base").await;
    library
        .ingest(
            movie,
            Tmdb,
            &[
                text("de", Title, "Die Insel"),
                text("en", Overview, "A sheltered bay."),
            ],
        )
        .await;
    let initial = viewer.detail(movie).await;
    assert_eq!(initial["Name"], "Die Insel");
    assert_eq!(initial["Overview"], "A sheltered bay.");
    library
        .ingest(
            movie,
            Tvdb,
            &[text("de", Overview, "Eine geschützte Bucht.")],
        )
        .await;
    let page = viewer.get(LIST).await;
    let detail = viewer.detail(movie).await;
    assert_eq!(page["TotalRecordCount"], 1);
    for item in [&page["Items"][0], &detail] {
        assert_eq!(item["Id"], initial["Id"]);
        assert_eq!(item["Name"], "Die Insel");
        assert_eq!(item["Overview"], "Eine geschützte Bucht.");
        assert!(item.get("OriginalTitle").is_none());
        assert!(item.get("Taglines").is_none());
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t3_correction_is_local_and_refresh_reorders_search_and_pages_before_limit(pool: PgPool) {
    let library = Library::new(&pool, "movies").await;
    let german = library.viewer("Mika", Some("de")).await;
    let english = library.viewer("Lee", Some("en")).await;
    let movie = library.item(Item::Movie, "Base").await;
    let middle = library.item(Item::Movie, "Mitte").await;
    library
        .ingest(
            movie,
            Tmdb,
            &[text("de", Title, "Anfang"), text("en", Title, "Zulu")],
        )
        .await;
    metadata::correct(&pool, library.admin, movie, text("de", Title, "Ziel"))
        .await
        .unwrap();
    english
        .assert_pages([(middle, "Mitte"), (movie, "Zulu")])
        .await;
    english.assert_search("Zulu", Some(movie)).await;
    assert_eq!(german.detail(movie).await["Name"], "Ziel");

    library
        .ingest(
            movie,
            Tmdb,
            &[text("de", Title, "Neu"), text("en", Title, "Alpha")],
        )
        .await;
    english
        .assert_pages([(movie, "Alpha"), (middle, "Mitte")])
        .await;
    german
        .assert_pages([(middle, "Mitte"), (movie, "Ziel")])
        .await;
    assert_eq!(english.detail(movie).await["Name"], "Alpha");
    assert_eq!(german.detail(movie).await["Name"], "Ziel");
    english.assert_search("Alpha", Some(movie)).await;
    english.assert_search("Zulu", None).await;
    german.assert_search("Ziel", Some(movie)).await;
    german.assert_search("Alpha", None).await;

    accounts::set_grant(
        &pool,
        library.admin,
        english.login.session.user_id,
        library.id,
        false,
    )
    .await
    .unwrap();
    english.assert_search("Alpha", None).await;
    let denied = english
        .request(&format!("/Items/{movie}"), StatusCode::NOT_FOUND)
        .await;
    assert!(denied.get("Name").is_none());
    german.assert_search("Ziel", Some(movie)).await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn series_season_and_episode_keep_their_ids_and_numbers_across_languages(pool: PgPool) {
    let library = Library::new(&pool, "shows").await;
    let german = library.viewer("Jan", Some("de")).await;
    let english = library.viewer("Sam", Some("en")).await;
    let series = library.item(Item::Series, "Series").await;
    let season = library
        .item(
            Item::Season {
                series_id: series,
                number: 2,
            },
            "Season",
        )
        .await;
    let episode = library
        .item(
            Item::Episode {
                season_id: season,
                number: 7,
            },
            "Episode",
        )
        .await;
    for (item, de, en) in [
        (series, "Hafen", "Harbor"),
        (season, "Winterzeit", "Wintertime"),
        (episode, "Ankunft", "Arrival"),
    ] {
        library
            .ingest(item, Tvdb, &[text("de", Title, de), text("en", Title, en)])
            .await;
    }
    for (viewer, show, part, name) in [
        (&german, "Hafen", "Winterzeit", "Ankunft"),
        (&english, "Harbor", "Wintertime", "Arrival"),
    ] {
        assert_eq!(viewer.detail(series).await["Name"], show);
        let season_detail = viewer.detail(season).await;
        assert_eq!(season_detail["Name"], part);
        assert_eq!(season_detail["IndexNumber"], 2);
        let page = viewer
            .get(&format!("/Shows/{series}/Episodes?SeasonId={season}"))
            .await;
        assert_eq!(page["TotalRecordCount"], 1);
        let detail = viewer.detail(episode).await;
        for item in [&page["Items"][0], &detail] {
            assert_eq!(item["Id"], episode.simple().to_string());
            assert_eq!(item["SeriesId"], series.simple().to_string());
            assert_eq!(item["SeasonId"], season.simple().to_string());
            assert_eq!(item["SeriesName"], show);
            assert_eq!(item["SeasonName"], part);
            assert_eq!(item["Name"], name);
            assert_eq!(item["ParentIndexNumber"], 2);
            assert_eq!(item["IndexNumber"], 7);
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn tvdb_translation_uses_the_episode_id_and_never_renumbers_it(pool: PgPool) {
    use gms_server::providers::{Request, TextSource, refresh_text};
    use gms_store::catalog::{ExternalId, ItemKind};
    let library = Library::new(&pool, "shows").await;
    let german = library.viewer("Jan", None).await;
    let english = library.viewer("Sam", Some("en")).await;
    let series = library.item(Item::Series, "Harbor").await;
    let season = library
        .item(
            Item::Season {
                series_id: series,
                number: 1,
            },
            "Winter",
        )
        .await;
    let episode = library
        .item(
            Item::Episode {
                season_id: season,
                number: 3,
            },
            "Three",
        )
        .await;
    catalog::save_external_id(
        &mut pool.acquire().await.unwrap(),
        episode,
        ExternalId {
            source: "tvdb",
            instance: "sonarr:test",
            kind: ItemKind::Episode,
            value: "7003",
        },
    )
    .await
    .unwrap();
    let mut paths = Vec::new();
    refresh_text(&pool,library.admin,episode,TextSource::Tvdb{language:"de"},async |request| {
        let bytes = match &request {
            Request::Tvdb(path) if path=="/v4/languages" => br#"{"status":"success","data":[{"id":"eng","shortCode":"en"},{"id":"deu","shortCode":"de"}]}"#.as_slice(),
            Request::Tvdb(path) if path=="/v4/episodes/7003/translations/deu" => br#"{"status":"success","data":{"language":"deu","name":"Flut","episodeNumber":4}}"#,
            _ => panic!("wrong provider route: {request:?}"),
        };
        paths.push(request);
        Ok(bytes.to_vec())
    }).await.unwrap();
    assert_eq!(paths.len(), 2);
    for (viewer, title) in [(&german, "Flut"), (&english, "Three")] {
        let page = viewer
            .get(&format!("/Shows/{series}/Episodes?SeasonId={season}"))
            .await;
        assert_eq!(page["TotalRecordCount"], 1);
        let row = &page["Items"][0];
        assert_eq!(row["Id"], episode.simple().to_string());
        assert_eq!(row["Name"], title);
        assert_eq!(row["IndexNumber"], 3);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn tmdb_refresh_verifies_the_provider_id_after_the_network_read(pool: PgPool) {
    use gms_server::providers::{Request, TextSource, Unavailable, refresh_text};
    use gms_store::catalog::{ExternalId, ItemKind};
    let library = Library::new(&pool, "movies").await;
    let viewer = library.viewer("Leslie", None).await;
    let movie = library.item(Item::Movie, "Original").await;
    let actor = library.admin;
    assert!(
        refresh_text(&pool, actor, movie, TextSource::Tmdb, async |_| panic!(
            "no mapping"
        ))
        .await
        .is_err()
    );
    let id = catalog::save_external_id(
        &mut pool.acquire().await.unwrap(),
        movie,
        ExternalId {
            source: "tmdb",
            instance: "test",
            kind: ItemKind::Movie,
            value: "8123",
        },
    )
    .await
    .unwrap();
    let good = br#"{"id":8123,"translations":[{"iso_639_1":"de","iso_3166_1":"DE","data":{"title":"Welle"}}]}"#;
    assert!(
        refresh_text(
            &pool,
            viewer.login.session.user_id,
            movie,
            TextSource::Tmdb,
            async |_| panic!("viewer")
        )
        .await
        .is_err()
    );
    refresh_text(&pool, actor, movie, TextSource::Tmdb, async |request| {
        assert_eq!(request, Request::Tmdb("/3/movie/8123/translations".into()));
        Ok(good.to_vec())
    })
    .await
    .unwrap();
    assert_eq!(viewer.detail(movie).await["Name"], "Welle");
    assert!(
        refresh_text(&pool, actor, movie, TextSource::Tmdb, async |_| Err(
            Unavailable
        ))
        .await
        .is_err()
    );
    let stale = refresh_text(&pool,actor,movie,TextSource::Tmdb,async |_| {
        sqlx::query("UPDATE external_ids SET external_id='8124' WHERE id=$1").bind(id).execute(&pool).await.unwrap();
        Ok(br#"{"id":8123,"translations":[{"iso_639_1":"de","iso_3166_1":"DE","data":{"title":"Mirage"}}]}"#.to_vec())
    }).await;
    assert!(stale.is_err());
    assert_eq!(viewer.detail(movie).await["Name"], "Welle");
}
