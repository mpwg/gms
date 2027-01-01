// SPDX-License-Identifier: AGPL-3.0-or-later

//! #48/#49. Synthetic Radarr 7.1.2.11103 and Sonarr 4.0.20.3014 API v3
//! responses, per contracts/arr.md. Only a service's own active titles
//! should appear in its Jellyfin 12.4.0 Items lookup.

use std::fs;

use gms_store::{
    catalog::{self, ExternalId, ItemKind},
    managed::{self, Error, Service},
    managed_lookup::{
        Episode, Hit, episodes, lookup, scope, series_subtitle_sources, services, subtitle_sources,
        subtitle_targets,
    },
    scan::scan_root,
};
use sqlx::PgPool;
use tempfile::TempDir;
use uuid::Uuid;

// Matroska v4 with track 1, two-channel Opus.
const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
                  \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
                  \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
                  \xe1\x83\x9f\x81\x02";

struct Library {
    actor: Uuid,
    library: Uuid,
    instance: Uuid,
    root: Uuid,
    dir: TempDir,
}

async fn setup(pool: &PgPool, service: Service) -> Library {
    let actor = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ('Operator','admin',true) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let kind = match service {
        Service::Radarr => "movies",
        Service::Sonarr => "shows",
    };
    let library =
        sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ('Test',$1) RETURNING id")
            .bind(kind)
            .fetch_one(pool)
            .await
            .unwrap();
    let dir = tempfile::tempdir().unwrap();
    for folder in ["Amber", "Blue"] {
        fs::create_dir(dir.path().join(folder)).unwrap();
        fs::write(dir.path().join(folder).join("Clip.mkv"), MKV).unwrap();
    }
    let local = dir.path().canonicalize().unwrap();
    let root = catalog::register_root(
        &mut pool.acquire().await.unwrap(),
        library,
        local.to_str().unwrap(),
    )
    .await
    .unwrap();
    scan_root(pool, actor, root).await.unwrap();
    let instance = managed::register(pool, actor, library, service)
        .await
        .unwrap();
    managed::map_root(pool, actor, instance, "/media", root)
        .await
        .unwrap();
    Library {
        actor,
        library,
        instance,
        root,
        dir,
    }
}

const MOVIES: &[u8] = br#"[
    {"id":1,"title":"Blue","path":"/media/Blue","year":2001,"tmdbId":890,"movieFileId":81},
    {"id":2,"title":"Amber","path":"/media/Amber","year":2024,"tmdbId":123,"movieFileId":82}
]"#;
const FILES: &[u8] = br#"[
    {"id":81,"movieId":1,"relativePath":"Clip.mkv"},
    {"id":82,"movieId":2,"relativePath":"Clip.mkv"}
]"#;

async fn categories(pool: &PgPool, instance: Uuid, item: Uuid) -> (Option<String>, Vec<String>) {
    sqlx::query_as(
        "SELECT sort_title,genres FROM managed_titles WHERE instance_id=$1 AND item_id=$2",
    )
    .bind(instance)
    .bind(item)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn radarr_categories_follow_the_item_in_only_the_refreshed_instance(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    let other = managed::register(&pool, lib.actor, lib.library, Service::Radarr)
        .await
        .unwrap();
    managed::map_root(&pool, lib.actor, other, "/media", lib.root)
        .await
        .unwrap();
    let initial = br#"[{"id":1,"title":"Blue","path":"/media/Blue","year":2001,
        "sortTitle":" Blue, The ", "genres":["Adventure"," Drama ","Adventure"],
        "movieFile":{"id":81,"relativePath":"Clip.mkv"}}]"#;
    let changed = br#"[{"id":1,"title":"Blue","path":"/media/Blue","year":2001,
        "sortTitle":"Blue","genres":["Comedy"],
        "movieFile":{"id":81,"relativePath":"Clip.mkv"}}]"#;
    let import = async |instance, data: &[u8]| {
        managed::radarr(&pool, lib.actor, instance, data, b"[]")
            .await
            .unwrap();
        let hits = lookup(&pool, lib.actor, instance, ItemKind::Movie, &[2001])
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        hits[0].id
    };
    let movie = import(lib.instance, initial).await;
    let second = import(other, initial).await;
    assert_ne!(movie, second);
    let original = (
        Some("Blue, The".into()),
        vec!["Adventure".into(), "Drama".into()],
    );
    assert_eq!(categories(&pool, lib.instance, movie).await, original);
    assert_eq!(import(lib.instance, changed).await, movie);
    assert_eq!(
        categories(&pool, lib.instance, movie).await,
        (Some("Blue".into()), vec!["Comedy".into()])
    );
    managed::radarr(&pool, lib.actor, lib.instance, MOVIES, FILES)
        .await
        .unwrap();
    assert_eq!(categories(&pool, lib.instance, movie).await, (None, vec![]));
    assert_eq!(categories(&pool, other, second).await, original);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn radarr_returns_service_paths_and_movie_ids_with_optional_year_filter(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    let import = || managed::radarr(&pool, lib.actor, lib.instance, MOVIES, FILES);
    for _ in 0..2 {
        assert_eq!(import().await.unwrap().linked, 2);
    }
    let movie = async |value: &str| {
        catalog::find_item(
            &mut pool.acquire().await.unwrap(),
            lib.library,
            ExternalId {
                source: "radarr",
                instance: &lib.instance.simple().to_string(),
                kind: ItemKind::Movie,
                value,
            },
        )
        .await
        .unwrap()
        .unwrap()
    };
    let amber = Hit {
        id: movie("2").await,
        name: "Amber".into(),
        path: "/media/Amber".into(),
        year: Some(2024),
        provider: Some(123),
    };
    let blue = Hit {
        id: movie("1").await,
        name: "Blue".into(),
        path: "/media/Blue".into(),
        year: Some(2001),
        provider: Some(890),
    };
    let find = async |years: &[i32]| {
        lookup(&pool, lib.actor, lib.instance, ItemKind::Movie, years)
            .await
            .unwrap()
    };
    assert_eq!(find(&[]).await, [amber.clone(), blue.clone()]);
    assert_eq!(find(&[2024, 2024]).await, std::slice::from_ref(&amber));
    assert_eq!(find(&[2001, 2024]).await, [amber.clone(), blue]);
    assert!(find(&[1987]).await.is_empty());
    fs::remove_file(lib.dir.path().join("Blue/Clip.mkv")).unwrap();
    scan_root(&pool, lib.actor, lib.root).await.unwrap();
    assert_eq!(find(&[]).await, [amber]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn service_list_only_returns_requested_instances_to_an_enabled_admin(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    let other = managed::register(&pool, lib.actor, lib.library, Service::Radarr)
        .await
        .unwrap();
    let viewer = gms_store::accounts::create_pending_user(&pool, lib.actor, "Lee")
        .await
        .unwrap();
    let ids = [lib.instance, Uuid::nil(), lib.instance];
    assert_eq!(
        services(&pool, lib.actor, &ids).await.unwrap(),
        [(lib.instance, Service::Radarr)]
    );
    assert!(services(&pool, lib.actor, &[]).await.unwrap().is_empty());
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(lib.actor)
        .execute(&pool)
        .await
        .unwrap();
    for actor in [lib.actor, viewer, Uuid::nil()] {
        assert_eq!(
            services(&pool, actor, &[other]).await,
            Err(Error::Forbidden)
        );
        assert_eq!(services(&pool, actor, &[]).await, Err(Error::Forbidden));
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn scope_excludes_other_roots_in_the_same_library(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    let other = managed::register(&pool, lib.actor, lib.library, Service::Radarr)
        .await
        .unwrap();
    let mut db = pool.acquire().await.unwrap();
    let second = catalog::register_root(&mut db, lib.library, "/fixture/second")
        .await
        .unwrap();
    let third = catalog::register_root(&mut db, lib.library, "/fixture/third")
        .await
        .unwrap();
    drop(db);
    managed::map_root(&pool, lib.actor, lib.instance, "/more", second)
        .await
        .unwrap();
    managed::map_root(&pool, lib.actor, other, "/media", third)
        .await
        .unwrap();
    let mut roots = vec![lib.root, second];
    roots.sort();
    let active = scope(&pool, lib.actor, lib.instance).await.unwrap();
    assert_eq!(active.service, Service::Radarr);
    assert_eq!(active.roots, roots);
    assert_eq!(active.library, lib.library);
    assert_eq!(active.name, "Test");
    sqlx::query("UPDATE libraries SET name='Cinema' WHERE id=$1")
        .bind(lib.library)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        scope(&pool, lib.actor, lib.instance).await.unwrap().name,
        "Cinema"
    );
}

// #53. Synthetic Sonarr 4.0.20.3014 v3 records. Bazarr can look up an
// episode by its series and slot even when it shares a file with another.
// https://wiki.bazarr.media/Additional-Configuration/Jellyfin/
const SHOWS: &[u8] = br#"[
    {"id":7,"title":"Wave","path":"/media/Blue","tvdbId":999},
    {"id":8,"title":"Sand","path":"/media/Amber"}
]"#;
const EPISODES: &[u8] = br#"[
    {"id":21,"seriesId":7,"seasonNumber":1,"episodeNumber":3,"title":"Three","episodeFileId":81},
    {"id":22,"seriesId":7,"seasonNumber":0,"episodeNumber":2,"title":"Extra","episodeFileId":81,"tvdbId":301},
    {"id":23,"seriesId":8,"seasonNumber":1,"episodeNumber":3,"title":"Other","episodeFileId":82}
]"#;
const EPISODE_FILES: &[u8] = br#"[
    {"id":81,"seriesId":7,"relativePath":"Clip.mkv"},
    {"id":82,"seriesId":8,"relativePath":"Clip.mkv"}
]"#;

async fn wave(pool: &PgPool, lib: &Library, instance: Uuid) -> Uuid {
    let report = managed::sonarr(pool, lib.actor, instance, SHOWS, EPISODES, EPISODE_FILES)
        .await
        .unwrap();
    assert_eq!(report.linked, 3);
    lookup(pool, lib.actor, instance, ItemKind::Series, &[])
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.provider == Some(999))
        .unwrap()
        .id
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn sonarr_categories_are_published_with_the_episode_links_or_rolled_back(pool: PgPool) {
    let lib = setup(&pool, Service::Sonarr).await;
    let show = wave(&pool, &lib, lib.instance).await;
    let series = br#"[{"id":7,"title":"Wave","path":"/media/Blue","tvdbId":999,
                       "sortTitle":" Wave, The ","genres":[" Drama ","Drama","Mystery"]}]"#;
    let files = br#"[{"id":81,"seriesId":7,"relativePath":"Clip.mkv"}]"#;
    // Episode 22 already belongs to TVDB 301. A reassignment fails *after*
    // the series metadata has been saved in the publishing transaction.
    let import = async |tvdb: i32| {
        let episode = format!(
            r#"[{{"id":22,"seriesId":7,"seasonNumber":0,"episodeNumber":2,
            "title":"Extra","episodeFileId":81,"tvdbId":{tvdb}}}]"#
        );
        managed::sonarr(
            &pool,
            lib.actor,
            lib.instance,
            series,
            episode.as_bytes(),
            files,
        )
        .await
    };
    assert_eq!(import(302).await, Err(Error::Conflict));
    assert_eq!(categories(&pool, lib.instance, show).await, (None, vec![]));
    assert_eq!(import(301).await.unwrap().linked, 1);
    assert_eq!(
        categories(&pool, lib.instance, show).await,
        (
            Some("Wave, The".into()),
            vec!["Drama".into(), "Mystery".into()]
        )
    );
}

// #53. Bazarr 1.6.3 posts the title directory returned by Items as the
// modified path to Jellyfin 12.4.0 Library/Media/Updated.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn subtitle_targets_match_exact_active_title_directories_in_one_batch(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    managed::radarr(&pool, lib.actor, lib.instance, MOVIES, FILES)
        .await
        .unwrap();
    let films = lookup(&pool, lib.actor, lib.instance, ItemKind::Movie, &[])
        .await
        .unwrap();
    let amber = ("/media/Amber".to_owned(), films[0].id);
    let blue = ("/media/Blue".to_owned(), films[1].id);
    let find = async |paths: &[String]| {
        let mut rows = subtitle_targets(&pool, lib.actor, lib.instance, paths)
            .await
            .unwrap()
            .into_iter()
            .map(|t| (t.path, t.item))
            .collect::<Vec<_>>();
        rows.sort();
        rows
    };
    let batch = [blue.0.clone(), amber.0.clone(), blue.0.clone()];
    assert_eq!(find(&batch).await, [amber.clone(), blue.clone()]);
    assert!(find(&[]).await.is_empty());
    let aliases = [
        "/media/Blu",
        "/media/blue",
        "/media/Blue/",
        "/media//Blue",
        "/media/Blue/Clip.mkv",
        "/media/Amber/../Blue",
        "/media/%",
        "/media/Bl_e",
    ];
    assert!(find(&aliases.map(str::to_owned)).await.is_empty());
    assert!(
        series_subtitle_sources(&pool, lib.actor, lib.instance, blue.1, None)
            .await
            .unwrap()
            .is_empty()
    );
    let absent = br#"[{"id":1,"title":"Blue","path":"/media/Blue","hasFile":false}]"#;
    managed::radarr(&pool, lib.actor, lib.instance, absent, b"[]")
        .await
        .unwrap();
    assert_eq!(find(&batch).await, [amber]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn subtitle_targets_return_every_active_id_for_an_ambiguous_path(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    fs::write(lib.dir.path().join("Blue/Second.mkv"), MKV).unwrap();
    scan_root(&pool, lib.actor, lib.root).await.unwrap();
    let films = br#"[
        {"id":1,"title":"One","path":"/media/Blue","movieFile":{"id":81,"relativePath":"Clip.mkv"}},
        {"id":2,"title":"Two","path":"/media/Blue","movieFile":{"id":82,"relativePath":"Second.mkv"}}
    ]"#;
    let report = managed::radarr(&pool, lib.actor, lib.instance, films, b"[]")
        .await
        .unwrap();
    assert_eq!(report.linked, 2);
    let paths = ["/media/Blue".to_owned()];
    let rows = subtitle_targets(&pool, lib.actor, lib.instance, &paths)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|t| t.path == paths[0]));
    assert_ne!(rows[0].item, rows[1].item);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn series_subtitle_sources_only_refresh_the_matched_series_and_instance(pool: PgPool) {
    let lib = setup(&pool, Service::Sonarr).await;
    fs::write(lib.dir.path().join("Blue/Next.mkv"), MKV).unwrap();
    scan_root(&pool, lib.actor, lib.root).await.unwrap();
    let show = wave(&pool, &lib, lib.instance).await;
    let next = br#"[{"id":24,"seriesId":7,"seasonNumber":2,"episodeNumber":1,"title":"Next","episodeFileId":83}]"#;
    let file = br#"[{"id":83,"seriesId":7,"relativePath":"Next.mkv"}]"#;
    managed::sonarr(&pool, lib.actor, lib.instance, SHOWS, next, file)
        .await
        .unwrap();
    let rows = episodes(&pool, lib.actor, lib.instance, show)
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    let other = managed::register(&pool, lib.actor, lib.library, Service::Sonarr)
        .await
        .unwrap();
    managed::map_root(&pool, lib.actor, other, "/media", lib.root)
        .await
        .unwrap();
    let foreign = wave(&pool, &lib, other).await;
    let page = async |id, after| {
        series_subtitle_sources(&pool, lib.actor, lib.instance, id, after)
            .await
            .unwrap()
    };
    let all = page(show, None).await;
    assert_eq!(all.len(), 2);
    for item in [rows[0].id.min(rows[1].id), rows[2].id] {
        assert!(all.iter().any(|source| source.item == item));
    }
    let remaining = page(show, Some(all[0].file)).await;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].file, all[1].file);
    assert!(page(show, Some(all[1].file)).await.is_empty());
    let targets = subtitle_targets(&pool, lib.actor, lib.instance, &["/media/Blue".into()])
        .await
        .unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].item, show);
    for wrong in [lib.library, foreign, rows[0].id, Uuid::nil()] {
        assert!(page(wrong, None).await.is_empty());
    }
    assert!(
        subtitle_sources(&pool, lib.actor, lib.instance, show, None)
            .await
            .unwrap()
            .is_empty()
    );
}

// #53. Jellyfin 12.4.0 RefreshItem targets an item or library directly.
// The unit of work is one file even when Sonarr links multiple episodes.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn subtitle_sources_keep_exact_episode_targets_but_batch_each_file_once(pool: PgPool) {
    let lib = setup(&pool, Service::Sonarr).await;
    let show = wave(&pool, &lib, lib.instance).await;
    let rows = episodes(&pool, lib.actor, lib.instance, show)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    let file: Uuid =
        sqlx::query_scalar("SELECT id FROM media_files WHERE relative_path='Blue/Clip.mkv'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let other = managed::register(&pool, lib.actor, lib.library, Service::Sonarr)
        .await
        .unwrap();
    managed::map_root(&pool, lib.actor, other, "/media", lib.root)
        .await
        .unwrap();
    wave(&pool, &lib, other).await;
    let find = async |instance, target| {
        subtitle_sources(&pool, lib.actor, instance, target, None)
            .await
            .unwrap()
            .into_iter()
            .map(|s| (s.item, s.file))
            .collect::<Vec<_>>()
    };
    for row in &rows {
        assert_eq!(find(lib.instance, row.id).await, [(row.id, file)]);
        assert!(find(other, row.id).await.is_empty());
    }
    assert!(find(lib.instance, show).await.is_empty());
    assert!(find(lib.instance, Uuid::nil()).await.is_empty());
    let all = find(lib.instance, lib.library).await;
    assert_eq!(all.len(), 2);
    assert!(all.contains(&(rows[0].id.min(rows[1].id), file)));
    assert!(all[0].1 < all[1].1);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn subtitle_sources_page_by_file_without_repeating_the_cursor(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    let mut movies = Vec::new();
    for id in 1..=129 {
        let folder = lib.dir.path().join(id.to_string());
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("Clip.mkv"), MKV).unwrap();
        movies.push(format!(
            r#"{{"id":{id},"title":"Film {id}","path":"/media/{id}","movieFile":{{"id":{id},"relativePath":"Clip.mkv"}}}}"#
        ));
    }
    scan_root(&pool, lib.actor, lib.root).await.unwrap();
    let snapshot = format!("[{}]", movies.join(","));
    let report = managed::radarr(&pool, lib.actor, lib.instance, snapshot.as_bytes(), b"[]")
        .await
        .unwrap();
    assert_eq!(report.linked, 129);
    let page = async |after| {
        subtitle_sources(&pool, lib.actor, lib.instance, lib.library, after)
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.file)
            .collect::<Vec<_>>()
    };
    let first = page(None).await;
    assert_eq!(first.len(), 128);
    assert!(first.windows(2).all(|pair| pair[0] < pair[1]));
    let last = page(first.last().copied()).await;
    assert_eq!(last.len(), 1);
    assert!(last[0] > first[127]);
    assert!(page(Some(last[0])).await.is_empty());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn subtitle_sources_require_a_live_admin(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    for (enabled, role) in [(true, "user"), (false, "admin")] {
        sqlx::query("UPDATE users SET enabled=$1,role=$2 WHERE id=$3")
            .bind(enabled)
            .bind(role)
            .bind(lib.actor)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            subtitle_sources(&pool, lib.actor, lib.instance, lib.library, None)
                .await
                .unwrap_err(),
            Error::Forbidden
        );
        assert_eq!(
            series_subtitle_sources(&pool, lib.actor, lib.instance, lib.library, None)
                .await
                .unwrap_err(),
            Error::Forbidden
        );
        assert_eq!(
            subtitle_targets(&pool, lib.actor, lib.instance, &[])
                .await
                .unwrap_err(),
            Error::Forbidden
        );
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn subtitle_sources_reject_withdrawn_or_retired_links_despite_a_manual_cut(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    managed::radarr(&pool, lib.actor, lib.instance, MOVIES, FILES)
        .await
        .unwrap();
    let movie = lookup(&pool, lib.actor, lib.instance, ItemKind::Movie, &[2001])
        .await
        .unwrap()[0]
        .id;
    let mut db = pool.acquire().await.unwrap();
    let file = catalog::choices(&mut db, lib.library, movie).await.unwrap()[0].file_id;
    let manual = catalog::edition(&mut db, movie, "Manual").await.unwrap();
    catalog::link_file(&mut db, manual, file).await.unwrap();
    drop(db);
    let find = async || {
        subtitle_sources(&pool, lib.actor, lib.instance, movie, None)
            .await
            .unwrap()
            .into_iter()
            .map(|s| (s.item, s.file))
            .collect::<Vec<_>>()
    };
    assert_eq!(find().await, [(movie, file)]);
    sqlx::query("UPDATE edition_files SET retired=true WHERE file_id=$1 AND edition_id<>$2")
        .bind(file)
        .bind(manual)
        .execute(&pool)
        .await
        .unwrap();
    assert!(find().await.is_empty());
    sqlx::query("UPDATE edition_files SET retired=false WHERE file_id=$1")
        .bind(file)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(find().await, [(movie, file)]);
    let absent = br#"[{"id":1,"title":"Blue","path":"/media/Blue","hasFile":false}]"#;
    managed::radarr(&pool, lib.actor, lib.instance, absent, b"[]")
        .await
        .unwrap();
    assert!(find().await.is_empty());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn subtitle_sources_require_current_mapping_path_and_file_identity(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    managed::radarr(&pool, lib.actor, lib.instance, MOVIES, FILES)
        .await
        .unwrap();
    let all = async || {
        subtitle_sources(&pool, lib.actor, lib.instance, lib.library, None)
            .await
            .unwrap()
    };
    assert_eq!(all().await.len(), 2);
    sqlx::query("UPDATE managed_roots SET remote='/elsewhere'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(all().await.is_empty());
    sqlx::query("UPDATE managed_roots SET remote='/media'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE managed_titles SET path='/media/Blu' WHERE path='/media/Blue'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(all().await.len(), 1);
    for change in [
        "UPDATE media_files SET available=false",
        "UPDATE media_files SET available=true,needs_review=true",
        "UPDATE media_files SET needs_review=false,fs_device=NULL,fs_inode=NULL,byte_length=NULL,modified_ns=NULL",
    ] {
        sqlx::query(change).execute(&pool).await.unwrap();
        assert!(all().await.is_empty(), "{change}");
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn episode_lookup_preserves_slots_and_scopes_the_remote_path_to_one_instance(pool: PgPool) {
    let lib = setup(&pool, Service::Sonarr).await;
    let show = wave(&pool, &lib, lib.instance).await;
    let other = managed::register(&pool, lib.actor, lib.library, Service::Sonarr)
        .await
        .unwrap();
    managed::map_root(&pool, lib.actor, other, "/media", lib.root)
        .await
        .unwrap();
    let another_show = wave(&pool, &lib, other).await;
    let episode = async |value: &str| {
        catalog::find_item(
            &mut pool.acquire().await.unwrap(),
            lib.library,
            ExternalId {
                source: "sonarr",
                instance: &lib.instance.simple().to_string(),
                kind: ItemKind::Episode,
                value,
            },
        )
        .await
        .unwrap()
        .unwrap()
    };
    let first = Episode {
        id: episode("22").await,
        season: 0,
        number: 2,
        name: "Extra".into(),
        path: "/media/Blue/Clip.mkv".into(),
        tvdb: Some(301),
    };
    let next = Episode {
        id: episode("21").await,
        season: 1,
        number: 3,
        name: "Three".into(),
        path: "/media/Blue/Clip.mkv".into(),
        tvdb: None,
    };
    let find = async |instance, series| episodes(&pool, lib.actor, instance, series).await.unwrap();
    assert_eq!(find(lib.instance, show).await, [first, next]);
    assert!(find(lib.instance, another_show).await.is_empty());
    assert!(find(other, show).await.is_empty());
    assert!(find(other, Uuid::nil()).await.is_empty());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn episode_lookup_never_guesses_an_ambiguous_or_unrelated_tvdb_id(pool: PgPool) {
    let lib = setup(&pool, Service::Sonarr).await;
    let show = wave(&pool, &lib, lib.instance).await;
    let read = async || {
        episodes(&pool, lib.actor, lib.instance, show)
            .await
            .unwrap()
    };
    let initial = read().await;
    assert_eq!(initial.len(), 2);
    let instance = format!("sonarr:{}", lib.instance.simple());
    let mut db = pool.acquire().await.unwrap();
    for (item, namespace, value) in [
        (initial[0].id, "other", "500"),
        (initial[1].id, "other", "501"),
        (initial[1].id, instance.as_str(), "2147483648"),
    ] {
        catalog::save_external_id(
            &mut db,
            item,
            ExternalId {
                source: "tvdb",
                instance: namespace,
                kind: ItemKind::Episode,
                value,
            },
        )
        .await
        .unwrap();
    }
    assert_eq!(read().await, initial);
    catalog::save_external_id(
        &mut db,
        initial[0].id,
        ExternalId {
            source: "tvdb",
            instance: &instance,
            kind: ItemKind::Episode,
            value: "302",
        },
    )
    .await
    .unwrap();
    let mut expected = initial;
    expected[0].tvdb = None;
    assert_eq!(read().await, expected);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn episode_lookup_checks_the_managed_link_even_when_a_manual_cut_is_playable(pool: PgPool) {
    let lib = setup(&pool, Service::Sonarr).await;
    let show = wave(&pool, &lib, lib.instance).await;
    let read = async || {
        episodes(&pool, lib.actor, lib.instance, show)
            .await
            .unwrap()
    };
    let initial = read().await;
    assert_eq!(initial.len(), 2);
    let mut db = pool.acquire().await.unwrap();
    let item = initial[0].id;
    let file = catalog::choices(&mut db, lib.library, item).await.unwrap()[0].file_id;
    let manual = catalog::edition(&mut db, item, "Other").await.unwrap();
    catalog::link_file(&mut db, manual, file).await.unwrap();
    sqlx::query(
        "UPDATE edition_files SET retired=true WHERE edition_id IN (
        SELECT edition_id FROM managed_sources WHERE item_id=$1)",
    )
    .bind(item)
    .execute(&mut *db)
    .await
    .unwrap();
    assert!(
        gms_store::browse::detail(&pool, lib.actor, item)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(read().await, initial[1..]);
    sqlx::query("UPDATE media_files SET needs_review=true WHERE id=$1")
        .bind(file)
        .execute(&mut *db)
        .await
        .unwrap();
    assert!(read().await.is_empty());
    sqlx::query("UPDATE media_files SET needs_review=false WHERE id=$1")
        .bind(file)
        .execute(&mut *db)
        .await
        .unwrap();
    drop(db);

    // A changed title directory may share a prefix with an old file.
    let moved = br#"[{"id":7,"title":"Wave","path":"/media/Blu","tvdbId":999}]"#;
    managed::sonarr(&pool, lib.actor, lib.instance, moved, b"[]", b"[]")
        .await
        .unwrap();
    assert!(read().await.is_empty());
    wave(&pool, &lib, lib.instance).await;
    assert_eq!(read().await, initial);
    fs::remove_file(lib.dir.path().join("Blue/Clip.mkv")).unwrap();
    scan_root(&pool, lib.actor, lib.root).await.unwrap();
    assert!(read().await.is_empty());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_second_instance_with_the_same_ids_and_files_has_its_own_metadata(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    managed::radarr(&pool, lib.actor, lib.instance, MOVIES, FILES)
        .await
        .unwrap();
    let other = managed::register(&pool, lib.actor, lib.library, Service::Radarr)
        .await
        .unwrap();
    assert!(
        scope(&pool, lib.actor, other)
            .await
            .unwrap()
            .roots
            .is_empty()
    );
    managed::map_root(&pool, lib.actor, other, "/second", lib.root)
        .await
        .unwrap();
    let movie = br#"[{"id":1,"title":"Sky","path":"/second/Blue","year":2015,"tmdbId":444,"movieFileId":81}]"#;
    let file = br#"[{"id":81,"movieId":1,"relativePath":"Clip.mkv"}]"#;
    managed::radarr(&pool, lib.actor, other, movie, file)
        .await
        .unwrap();
    let find = async |instance| {
        lookup(&pool, lib.actor, instance, ItemKind::Movie, &[])
            .await
            .unwrap()
    };
    let first = find(lib.instance).await;
    let second = find(other).await;
    assert_eq!(first.len(), 2);
    assert_eq!(second.len(), 1);
    assert!(first.iter().all(|row| row.id != second[0].id));
    assert_eq!(second[0].path, "/second/Blue");
    assert_eq!(second[0].provider, Some(444));

    let corrected = br#"[{"id":1,"title":"Sky II","path":"/second/Amber","movieFileId":82}]"#;
    let replacement = br#"[{"id":82,"movieId":1,"relativePath":"Clip.mkv"}]"#;
    managed::radarr(&pool, lib.actor, other, corrected, replacement)
        .await
        .unwrap();
    assert_eq!(
        find(other).await,
        [Hit {
            id: second[0].id,
            name: "Sky II".into(),
            path: "/second/Amber".into(),
            year: None,
            provider: None,
        }]
    );
    assert!(
        lookup(&pool, lib.actor, other, ItemKind::Movie, &[2015])
            .await
            .unwrap()
            .is_empty()
    );
    let absent = br#"[{"id":1,"title":"Sky II","path":"/second/Amber","hasFile":false}]"#;
    managed::radarr(&pool, lib.actor, other, absent, b"[]")
        .await
        .unwrap();
    assert!(find(other).await.is_empty());
    assert_eq!(find(lib.instance).await, first);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn sonarr_returns_one_series_with_the_tvdb_id_for_two_shared_episodes(pool: PgPool) {
    let lib = setup(&pool, Service::Sonarr).await;
    let series = br#"[{"id":7,"title":"Wave","path":"/media/Blue","year":2020,"tvdbId":999}]"#;
    let episodes = br#"[
        {"id":22,"seriesId":7,"seasonNumber":1,"episodeNumber":2,"title":"Two","episodeFileId":81},
        {"id":23,"seriesId":7,"seasonNumber":1,"episodeNumber":3,"title":"Three","episodeFileId":81}
    ]"#;
    let files = br#"[{"id":81,"seriesId":7,"relativePath":"Clip.mkv"}]"#;
    let report = managed::sonarr(&pool, lib.actor, lib.instance, series, episodes, files)
        .await
        .unwrap();
    assert_eq!(report.linked, 2);
    let rows = lookup(&pool, lib.actor, lib.instance, ItemKind::Series, &[2020])
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "Wave");
    assert_eq!(rows[0].year, Some(2020));
    assert_eq!(rows[0].path, "/media/Blue");
    assert_eq!(rows[0].provider, Some(999));
    assert_eq!(
        scope(&pool, lib.actor, lib.instance).await.unwrap().service,
        Service::Sonarr
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn queries_require_a_live_admin_and_a_matching_instance(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    let wrong = Uuid::new_v4();
    assert_eq!(scope(&pool, lib.actor, wrong).await, Err(Error::Invalid));
    for instance in [lib.instance, wrong] {
        assert_eq!(
            episodes(&pool, lib.actor, instance, wrong).await,
            Err(Error::Invalid)
        );
    }
    assert_eq!(
        lookup(&pool, lib.actor, wrong, ItemKind::Movie, &[]).await,
        Err(Error::Invalid)
    );
    for kind in [ItemKind::Series, ItemKind::Season, ItemKind::Episode] {
        assert_eq!(
            lookup(&pool, lib.actor, lib.instance, kind, &[]).await,
            Err(Error::Invalid)
        );
    }
    for (enabled, role) in [(true, "user"), (false, "admin")] {
        sqlx::query("UPDATE users SET enabled=$1,role=$2 WHERE id=$3")
            .bind(enabled)
            .bind(role)
            .bind(lib.actor)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            scope(&pool, lib.actor, lib.instance).await,
            Err(Error::Forbidden)
        );
        assert_eq!(
            episodes(&pool, lib.actor, lib.instance, wrong).await,
            Err(Error::Forbidden)
        );
        assert_eq!(
            lookup(&pool, lib.actor, lib.instance, ItemKind::Movie, &[]).await,
            Err(Error::Forbidden)
        );
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn metadata_cannot_point_to_an_item_in_another_library(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    managed::radarr(&pool, lib.actor, lib.instance, MOVIES, FILES)
        .await
        .unwrap();
    let other: Uuid = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Other','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let movie = catalog::create_item(
        &mut pool.acquire().await.unwrap(),
        other,
        catalog::Item::Movie,
        "Other",
    )
    .await
    .unwrap();
    let error =
        sqlx::query("UPDATE managed_titles SET item_id=$1 WHERE instance_id=$2 AND provider=123")
            .bind(movie)
            .bind(lib.instance)
            .execute(&pool)
            .await
            .unwrap_err();
    assert!(
        error
            .as_database_error()
            .unwrap()
            .is_foreign_key_violation()
    );
    let other_instance = managed::register(&pool, lib.actor, other, Service::Radarr)
        .await
        .unwrap();
    let error = sqlx::query("UPDATE managed_titles SET instance_id=$1 WHERE instance_id=$2")
        .bind(other_instance)
        .bind(lib.instance)
        .execute(&pool)
        .await
        .unwrap_err();
    assert!(
        error
            .as_database_error()
            .unwrap()
            .is_foreign_key_violation()
    );
    assert!(
        lookup(&pool, lib.actor, other_instance, ItemKind::Movie, &[])
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_manual_cut_cannot_keep_a_withdrawn_radarr_title_in_the_lookup(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    managed::radarr(&pool, lib.actor, lib.instance, MOVIES, FILES)
        .await
        .unwrap();
    let movie = lookup(&pool, lib.actor, lib.instance, ItemKind::Movie, &[2001])
        .await
        .unwrap()[0]
        .id;
    let mut db = pool.acquire().await.unwrap();
    let manual = catalog::edition(&mut db, movie, "Manual").await.unwrap();
    let source = catalog::choices(&mut db, lib.library, movie).await.unwrap()[0].file_id;
    catalog::link_file(&mut db, manual, source).await.unwrap();
    drop(db);
    let absent = br#"[{"id":1,"title":"Blue","path":"/media/Blue","hasFile":false}]"#;
    managed::radarr(&pool, lib.actor, lib.instance, absent, b"[]")
        .await
        .unwrap();
    assert!(
        gms_store::browse::detail(&pool, lib.actor, movie)
            .await
            .unwrap()
            .is_some()
    );
    let hits = lookup(&pool, lib.actor, lib.instance, ItemKind::Movie, &[])
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name, "Amber");
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn simultaneous_manager_updates_of_a_shared_directory_both_publish(pool: PgPool) {
    use std::time::Duration;
    let lib = setup(&pool, Service::Radarr).await;
    let other = managed::register(&pool, lib.actor, lib.library, Service::Radarr)
        .await
        .unwrap();
    managed::map_root(&pool, lib.actor, other, "/media", lib.root)
        .await
        .unwrap();
    let mut barrier = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM media_roots WHERE id=$1 FOR NO KEY UPDATE")
        .bind(lib.root)
        .execute(&mut *barrier)
        .await
        .unwrap();
    let operator: Uuid = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ('Second','admin',true) RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let launch = |id, actor| {
        let pool = pool.clone();
        tokio::spawn(async move {
            let initial = scope(&pool, actor, id).await.unwrap();
            let remote = managed::Snapshot::Radarr {
                movies: MOVIES.to_vec(),
                files: FILES.to_vec(),
            };
            managed::refresh(&pool, actor, id, &initial, remote).await
        })
    };
    let a = launch(lib.instance, lib.actor);
    let b = launch(other, operator);
    // Each publisher has read the filesystem but cannot yet take the root lock.
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let waiters: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database()
                 AND wait_event_type='Lock' AND query LIKE '%FOR NO KEY UPDATE OF r%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            if waiters == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both scans reached publication");
    barrier.commit().await.unwrap();
    for job in [a, b] {
        assert_eq!(job.await.unwrap().unwrap().linked, 2);
    }
    for id in [lib.instance, other] {
        assert_eq!(
            lookup(&pool, lib.actor, id, ItemKind::Movie, &[])
                .await
                .unwrap()
                .len(),
            2
        );
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_catalog_write_failure_rolls_back_the_scanned_directories(pool: PgPool) {
    let lib = setup(&pool, Service::Radarr).await;
    let initial = scope(&pool, lib.actor, lib.instance).await.unwrap();
    fs::remove_file(lib.dir.path().join("Amber/Clip.mkv")).unwrap();
    // Reject the second title after the scan and the first movie were written.
    sqlx::query("ALTER TABLE items ADD CHECK (name <> 'Amber')")
        .execute(&pool)
        .await
        .unwrap();
    let remote = managed::Snapshot::Radarr {
        movies: MOVIES.to_vec(),
        files: FILES.to_vec(),
    };
    assert_eq!(
        managed::refresh(&pool, lib.actor, lib.instance, &initial, remote).await,
        Err(Error::Database)
    );
    let state: (i64, i64, i64) = sqlx::query_as(
        "SELECT scan_generation, (SELECT count(*) FROM media_files WHERE available),
         (SELECT count(*) FROM items) FROM media_roots WHERE id=$1",
    )
    .bind(lib.root)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, (1, 2, 0));
}
