// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bazarr 1.6.3, built-in Jellyfin connection. See contracts/bazarr.md.

use super::*;
use gms_store::scan;

struct Fixture {
    app: Router,
    actor: Uuid,
    token: String,
    movies: Uuid,
    shows: Uuid,
    dir: tempfile::TempDir,
}

impl Fixture {
    async fn new(pool: &PgPool) -> Self {
        Self::mapped(pool, "/media").await
    }

    async fn mapped(pool: &PgPool, movies_root: &str) -> Self {
        let app = gms_server::router(pool.clone()).await.unwrap();
        let actor: Uuid = sqlx::query_scalar(
            "INSERT INTO users(username,role,enabled) VALUES ('Operator','admin',true) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let master = Arc::new(MasterKey::new([173; 32]));
        for label in ["Movies", "Shows", "Bazarr"] {
            api_keys::create(pool, actor, &master, label).await.unwrap();
        }
        let keys = api_keys::list(pool, actor, &master).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("remote.key");
        fs::write(&key, "test-service").unwrap();
        let mut rows = Vec::new();
        let mut ids = Vec::new();
        for (kind, service, files) in [
            ("movies", Service::Radarr, ["Inside", "Other"]),
            ("shows", Service::Sonarr, ["One", "Two"]),
        ] {
            let library: Uuid =
                sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ($1,$1) RETURNING id")
                    .bind(kind)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            let folder = dir.path().join(kind);
            fs::create_dir_all(folder.join("Amber")).unwrap();
            for stem in files {
                fs::write(folder.join(format!("Amber/{stem}.mkv")), MKV).unwrap();
            }
            let root = catalog::register_root(
                &mut pool.acquire().await.unwrap(),
                library,
                folder.canonicalize().unwrap().to_str().unwrap(),
            )
            .await
            .unwrap();
            scan::scan_root(pool, actor, root).await.unwrap();
            let instance = managed::register(pool, actor, library, service)
                .await
                .unwrap();
            let remote = if service == Service::Radarr {
                movies_root
            } else {
                "/media"
            };
            managed::map_root(pool, actor, instance, remote, root)
                .await
                .unwrap();
            match service {
                Service::Radarr => {
                    let movies = json!([{"id":1,"title":"Amber","year":2025,"path":format!("{remote}/Amber"),"tmdbId":123,"movieFileId":81}]).to_string();
                    let files = br#"[{"id":81,"movieId":1,"relativePath":"Inside.mkv"}]"#;
                    assert_eq!(
                        managed::radarr(pool, actor, instance, movies.as_bytes(), files)
                            .await
                            .unwrap()
                            .linked,
                        1
                    );
                }
                Service::Sonarr => {
                    let shows = br#"[{"id":1,"title":"Amber","year":2025,"path":"/media/Amber","tvdbId":321}]"#;
                    let episodes = br#"[
                        {"id":1,"seriesId":1,"seasonNumber":1,"episodeNumber":1,"episodeFileId":1,"title":"First","tvdbId":71},
                        {"id":2,"seriesId":1,"seasonNumber":2,"episodeNumber":1,"episodeFileId":2,"title":"Second","tvdbId":72}
                    ]"#;
                    let files = br#"[
                        {"id":1,"seriesId":1,"relativePath":"One.mkv"},
                        {"id":2,"seriesId":1,"relativePath":"Two.mkv"}
                    ]"#;
                    assert_eq!(
                        managed::sonarr(pool, actor, instance, shows, episodes, files)
                            .await
                            .unwrap()
                            .linked,
                        2
                    );
                }
            }
            rows.push(
                json!({"instance":instance,"operator":actor,"keyId":keys[rows.len()].id,
                "origin":"http://127.0.0.1:1","apiKeyFile":key,"subtitleKeyIds":[keys[2].id]}),
            );
            ids.push(library);
        }
        let config = dir.path().join("managers.json");
        fs::write(&config, json!(rows).to_string()).unwrap();
        let managers = Managers::start(pool, &config).unwrap();
        let app = app.layer(Extension(master)).layer(Extension(managers));
        Self {
            app,
            actor,
            token: keys[2].token.clone(),
            movies: ids[0],
            shows: ids[1],
            dir,
        }
    }

    fn search(parent: Uuid, kind: &str) -> String {
        format!(
            "/Items?ParentId={}&Recursive=true&IncludeItemTypes={kind}&Fields=Path,ProviderIds",
            parent.simple()
        )
    }

    async fn get(&self, route: &str) -> Value {
        let (code, body) = call(&self.app, &self.token, route, None).await;
        assert_eq!(code, 200, "GET {route}");
        serde_json::from_slice(&body).unwrap()
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn bazarr_lookup_checks_parent_kind_and_year_before_returning_provider_ids(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    for (parent, kind, provider, id) in [
        (f.movies, "Movie", "Tmdb", "123"),
        (f.shows, "Series", "Tvdb", "321"),
    ] {
        let query = Fixture::search(parent, kind);
        let page = f.get(&format!("{query}&Years=2025")).await;
        assert_eq!(page["TotalRecordCount"], 1);
        assert_eq!(page, f.get(&query).await);
        let entry = &page["Items"][0];
        assert_eq!(entry["ProviderIds"][provider], id);
        assert_eq!(entry["Type"], kind);
        assert_eq!(entry["ProductionYear"], 2025);
        assert_eq!(entry["Name"], "Amber");
        assert_eq!(entry["Path"], "/media/Amber");
        assert_eq!(
            f.get(&format!("{query}&Years=2020")).await["Items"],
            json!([])
        );
        assert_eq!(call(&f.app, "wrong", &query, None).await.0, 401);
    }
    for path in [
        QUERY.to_owned(),
        Fixture::search(f.shows, "Movie"),
        Fixture::search(f.movies, "Series"),
        Fixture::search(Uuid::new_v4(), "Movie"),
    ] {
        let (status, body) = call(&f.app, &f.token, &path, None).await;
        assert!(matches!(status.as_u16(), 400 | 403 | 404));
        assert!(body.is_empty() || !String::from_utf8_lossy(&body).contains("Amber"));
    }
    api_keys::revoke(&pool, f.actor, &f.token).await.unwrap();
    let path = Fixture::search(f.movies, "Movie");
    assert_eq!(call(&f.app, &f.token, &path, None).await.0, 401);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn bazarr_episode_lookup_separates_same_number_in_two_seasons(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    let shows = f.get(&Fixture::search(f.shows, "Series")).await;
    let series = shows["Items"][0]["Id"].as_str().unwrap();
    let mut ids = Vec::new();
    for (season, name, tvdb) in [(1, "First", "71"), (2, "Second", "72")] {
        let path = format!("/Shows/{series}/Episodes?Season={season}&Fields=ProviderIds");
        let page = f.get(&path).await;
        assert_eq!(page["TotalRecordCount"], 1);
        let item = &page["Items"][0];
        assert_eq!(item["Name"], name);
        assert_eq!(item["Type"], "Episode");
        assert_eq!(item["SeriesId"], series);
        assert_eq!(item["ParentIndexNumber"], season);
        assert_eq!(item["IndexNumber"], 1);
        assert_eq!(item["ProviderIds"]["Tvdb"], tvdb);
        assert!(item.get("Path").is_none());
        assert_eq!(call(&f.app, "bad", &path, None).await.0, 401);
        ids.push(item["Id"].as_str().unwrap().to_owned());
    }
    assert_ne!(ids[0], ids[1]);
    let path = format!("/Shows/{series}/Episodes");
    let page = f.get(&path).await;
    assert_eq!(page["TotalRecordCount"], 2);
    for item in page["Items"].as_array().unwrap() {
        assert!(item.get("ProviderIds").is_none());
        assert!(item.get("Path").is_none());
    }
    assert_eq!(f.get(&format!("{path}?Season=3")).await["Items"], json!([]));
    let unknown = format!(
        "/Shows/{}/Episodes?Season=2&Fields=ProviderIds",
        Uuid::new_v4().simple()
    );
    assert_eq!(f.get(&unknown).await["Items"], json!([]));
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(f.actor)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(call(&f.app, &f.token, &path, None).await.0, 403);
}

const TEXT: &[u8] = b"1\n00:00:00,000 --> 00:00:01,000\nGuten Tag\n\n";

fn refresh_path(id: &str, mode: &str) -> String {
    format!(
        "/Items/{id}/Refresh?MetadataRefreshMode={mode}&ImageRefreshMode={mode}&ReplaceAllMetadata=false&ReplaceAllImages=false"
    )
}

impl Fixture {
    async fn indices(&self, pool: &PgPool) -> Vec<String> {
        sqlx::query_scalar("SELECT name FROM subtitle_indices ORDER BY name")
            .fetch_all(pool)
            .await
            .unwrap()
    }
    async fn wait_for_indices(&self, pool: &PgPool, expected: &[&str]) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.indices(pool).await != expected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("subtitle refresh did not converge");
    }
    fn sidecars(&self) {
        for stem in [
            "movies/Amber/Inside",
            "movies/Amber/Other",
            "shows/Amber/One",
            "shows/Amber/Two",
        ] {
            fs::write(self.dir.path().join(format!("{stem}.de.srt")), TEXT).unwrap();
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn bazarr_updates_one_file_and_recovers_missed_changes_with_a_scoped_full_refresh(
    pool: PgPool,
) {
    let f = Fixture::new(&pool).await;
    f.sidecars();
    let generations = async || {
        sqlx::query_scalar::<_, i64>("SELECT scan_generation FROM media_roots ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap()
    };
    let before = generations().await;
    let movies = f.get(&Fixture::search(f.movies, "Movie")).await;
    let movie = movies["Items"][0]["Id"].as_str().unwrap();
    let shows = f.get(&Fixture::search(f.shows, "Series")).await;
    let series = shows["Items"][0]["Id"].as_str().unwrap();
    let episodes = f
        .get(&format!(
            "/Shows/{series}/Episodes?Season=2&Fields=ProviderIds"
        ))
        .await;
    let episode = episodes["Items"][0]["Id"].as_str().unwrap();
    let post = async |token: &str, id: &str, mode: &str| {
        let (status, bytes) = call(&f.app, token, &refresh_path(id, mode), Some(json!({}))).await;
        assert!(bytes.is_empty());
        status
    };
    assert_eq!(post("bad", movie, "ValidationOnly").await, 401);
    assert_eq!(
        post(&f.token, &Uuid::new_v4().simple().to_string(), "Default").await,
        404
    );
    assert_eq!(post(&f.token, series, "Default").await, 404);
    assert!(f.indices(&pool).await.is_empty());
    assert_eq!(post(&f.token, movie, "ValidationOnly").await, 204);
    f.wait_for_indices(&pool, &["Inside.de.srt"]).await;
    assert_eq!(post(&f.token, episode, "ValidationOnly").await, 204);
    f.wait_for_indices(&pool, &["Inside.de.srt", "Two.de.srt"])
        .await;
    assert_eq!(post(&f.token, episode, "ValidationOnly").await, 204);
    let whole = f.shows.simple().to_string();
    assert_eq!(post(&f.token, &whole, "Default").await, 204);
    f.wait_for_indices(&pool, &["Inside.de.srt", "One.de.srt", "Two.de.srt"])
        .await;
    assert_eq!(generations().await, before);
    api_keys::revoke(&pool, f.actor, &f.token).await.unwrap();
    assert_eq!(post(&f.token, &whole, "Default").await, 401);
    assert_eq!(post(&f.token, episode, "ValidationOnly").await, 401);
}

async fn batch(f: &Fixture, dirs: &[&str]) -> StatusCode {
    let updates: Vec<_> = dirs
        .iter()
        .map(|dir| json!({"Path":dir,"UpdateType":"Modified"}))
        .collect();
    call(&f.app, &f.token, UPDATE, Some(json!({"Updates":updates})))
        .await
        .0
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn bazarr_async_uses_only_exact_title_directories_and_validates_the_whole_batch(
    pool: PgPool,
) {
    let f = Fixture::mapped(&pool, "/movies").await;
    f.sidecars();
    let series = "/media/Amber";
    let movie = "/movies/Amber";
    assert_eq!(batch(&f, &[movie, "/media/Amber/../Amber"]).await, 404);
    assert_eq!(batch(&f, &["/media/Amb"]).await, 404);
    assert!(f.indices(&pool).await.is_empty());
    assert_eq!(batch(&f, &[series, series]).await, 204);
    f.wait_for_indices(&pool, &["One.de.srt", "Two.de.srt"])
        .await;
    assert_eq!(batch(&f, &[series, movie]).await, 204);
    f.wait_for_indices(&pool, &["Inside.de.srt", "One.de.srt", "Two.de.srt"])
        .await;
    api_keys::revoke(&pool, f.actor, &f.token).await.unwrap();
    assert_eq!(batch(&f, &[movie]).await, 401);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn bazarr_ambiguous_directory_never_chooses_a_file_and_allows_scoped_recovery(pool: PgPool) {
    let f = Fixture::new(&pool).await;
    f.sidecars();
    assert_eq!(batch(&f, &["/media/Amber"]).await, 409);
    assert!(f.indices(&pool).await.is_empty());
    let path = refresh_path(&f.shows.simple().to_string(), "Default");
    assert_eq!(call(&f.app, &f.token, &path, Some(json!({}))).await.0, 204);
    f.wait_for_indices(&pool, &["One.de.srt", "Two.de.srt"])
        .await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn bazarr_series_directory_preserves_the_other_season_when_episode_numbers_match(
    pool: PgPool,
) {
    use gms_store::{
        accounts,
        sessions::{self, Device},
    };
    let f = Fixture::mapped(&pool, "/movies").await;
    // The title and year are present even when the import lacks a TVDB ID.
    sqlx::query("UPDATE managed_titles SET provider=NULL WHERE library_id=$1")
        .bind(f.shows)
        .execute(&pool)
        .await
        .unwrap();
    let shows = f
        .get(&format!(
            "{}&Years=2025",
            Fixture::search(f.shows, "Series")
        ))
        .await;
    let entry = &shows["Items"][0];
    assert_eq!(entry["ProviderIds"], json!({}));
    assert_eq!(entry["Name"], "Amber");
    assert_eq!(entry["ProductionYear"], 2025);
    let series = entry["Id"].as_str().unwrap();
    let user = accounts::create_user(&pool, f.actor, "Viewer", "fixture".into())
        .await
        .unwrap();
    accounts::set_grant(&pool, f.actor, user, f.shows, true)
        .await
        .unwrap();
    let viewer = sessions::authenticate(
        &pool,
        "Viewer",
        "fixture".into(),
        Device {
            id: "tablet",
            name: "Tablet",
        },
    )
    .await
    .unwrap();
    let urls = async |season: u32| {
        let path = format!("/Shows/{series}/Episodes?Season={season}&Fields=ProviderIds");
        let page = f.get(&path).await;
        let id = page["Items"][0]["Id"].as_str().unwrap();
        let info = format!("/Items/{id}/PlaybackInfo");
        let (code, body) = call(&f.app, &viewer.token, &info, None).await;
        assert_eq!(code, 200);
        let value: Value = serde_json::from_slice(&body).unwrap();
        value["MediaSources"][0]["MediaStreams"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["IsExternal"] == true)
            .map(|row| row["DeliveryUrl"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    fs::write(f.dir.path().join("shows/Amber/One.de.srt"), TEXT).unwrap();
    let first = urls(1).await;
    assert_eq!(first.len(), 1);
    assert!(urls(2).await.is_empty());
    let changed = b"1\n00:00:00,000 --> 00:00:01,000\nGute Zeit\n\n";
    fs::write(f.dir.path().join("shows/Amber/Two.de.srt"), changed).unwrap();
    assert_eq!(batch(&f, &["/media/Amber"]).await, 204);
    f.wait_for_indices(&pool, &["One.de.srt", "Two.de.srt"])
        .await;
    assert_eq!(urls(1).await, first);
    let second = urls(2).await;
    assert_eq!(second.len(), 1);
    assert_ne!(first, second);
    for (url, expected) in [(&first[0], TEXT), (&second[0], changed.as_slice())] {
        let (status, bytes) = call(&f.app, &viewer.token, url, None).await;
        assert_eq!(status, 200);
        assert_eq!(bytes, expected);
    }
}
