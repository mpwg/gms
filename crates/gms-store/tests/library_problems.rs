// SPDX-License-Identifier: AGPL-3.0-or-later

//! #82. Synthetic scan rows and API v3 responses, as specified in contracts/arr.md.

use gms_store::{
    accounts::{self, AccountError},
    catalog::{self, Item},
    identification::record_plex,
    library_problems::{Problem, Reason, page},
    managed::{self, Service},
};
use sqlx::PgPool;
use uuid::Uuid;

struct Library {
    actor: Uuid,
    id: Uuid,
    file: Uuid,
    instance: Uuid,
}

impl Library {
    async fn new(pool: &PgPool, service: Service) -> Self {
        let kind = match service {
            Service::Radarr => "movies",
            Service::Sonarr => "shows",
        };
        let (actor, id, root, file) = sqlx::query_as(
            "WITH actor AS (
                INSERT INTO users(username,role,enabled) VALUES($1,'admin',true) RETURNING id
             ), library AS (
                INSERT INTO libraries(name,kind) VALUES($1,$1) RETURNING id
             ), root AS (
                INSERT INTO media_roots(library_id,path)
                SELECT id,'/private/' || $1 FROM library RETURNING id,library_id
             ), file AS (
                INSERT INTO media_files(library_id,root_id,relative_path,fs_device,fs_inode,byte_length,modified_ns)
                SELECT library_id,id,'Title/Disc.mkv',1,2,100,3 FROM root RETURNING id,library_id,root_id
             ) SELECT actor.id,file.library_id,file.root_id,file.id FROM actor,file",
        )
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap();
        let instance = managed::register(pool, actor, id, service).await.unwrap();
        managed::map_root(pool, actor, instance, "/remote", root)
            .await
            .unwrap();
        Self {
            actor,
            id,
            file,
            instance,
        }
    }

    async fn problems(&self, pool: &PgPool) -> Vec<Problem> {
        page(pool, self.actor, self.id, 0).await.unwrap().items
    }

    async fn hint(&self, pool: &PgPool, item: Uuid) {
        record_plex(pool, self.actor, self.file, item)
            .await
            .unwrap();
    }

    async fn import_movie(&self, pool: &PgPool) {
        managed::radarr(
            pool,
            self.actor,
            self.instance,
            br#"[{"id":7,"title":"Title","path":"/remote/Title","movieFileId":9}]"#,
            br#"[{"id":9,"movieId":7,"relativePath":"Disc.mkv"}]"#,
        )
        .await
        .unwrap();
    }

    async fn import_double_episode(&self, pool: &PgPool) {
        let episodes = br#"[
            {"id":10,"seriesId":1,"seasonNumber":1,"episodeNumber":1,"title":"One","episodeFileId":9},
            {"id":11,"seriesId":1,"seasonNumber":1,"episodeNumber":2,"title":"Two","episodeFileId":9}
        ]"#;
        managed::sonarr(
            pool,
            self.actor,
            self.instance,
            br#"[{"id":1,"title":"Title","path":"/remote/Title","tvdbId":123}]"#,
            episodes,
            br#"[{"id":9,"seriesId":1,"seasonNumber":1,"relativePath":"Disc.mkv"}]"#,
        )
        .await
        .unwrap();
    }

    async fn active(&self, pool: &PgPool) -> Vec<Uuid> {
        sqlx::query_scalar(
            "SELECT m.item_id FROM managed_sources m JOIN gms_active_files a USING(edition_id,file_id)
             WHERE m.file_id=$1 ORDER BY m.item_id",
        )
        .bind(self.file)
        .fetch_all(pool)
        .await
        .unwrap()
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plex_disagreement_is_visible_without_replacing_radarr_or_reactivating_a_retired_cut(
    pool: PgPool,
) {
    let l = Library::new(&pool, Service::Radarr).await;
    l.import_movie(&pool).await;
    let original = l.active(&pool).await;
    l.hint(&pool, original[0]).await;
    assert!(l.problems(&pool).await.is_empty());
    let other = catalog::create_item(
        &mut pool.acquire().await.unwrap(),
        l.id,
        Item::Movie,
        "Other",
    )
    .await
    .unwrap();
    l.hint(&pool, other).await;
    let problems = l.problems(&pool).await;
    assert_eq!(
        problems,
        [Problem {
            relative_path: "Title/Disc.mkv".into(),
            reason: Reason::RadarrHint
        }]
    );
    let reason = problems[0].reason.to_string();
    assert!(reason.contains("Plex") && reason.contains("Radarr"));
    assert_eq!(l.active(&pool).await, original);

    managed::radarr(
        &pool,
        l.actor,
        l.instance,
        br#"[{"id":7,"title":"Title","path":"/remote/Title","hasFile":false}]"#,
        b"[]",
    )
    .await
    .unwrap();
    assert_eq!(l.problems(&pool).await[0].reason, Reason::Withdrawn);
    assert!(l.active(&pool).await.is_empty());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn plex_can_match_any_of_the_episodes_sharing_a_sonarr_file(pool: PgPool) {
    let l = Library::new(&pool, Service::Sonarr).await;
    l.import_double_episode(&pool).await;
    let episodes = l.active(&pool).await;
    assert_eq!(episodes.len(), 2);
    for &episode in &episodes {
        l.hint(&pool, episode).await;
        assert!(l.problems(&pool).await.is_empty());
    }
    let season_id = sqlx::query_scalar("SELECT parent_id FROM items WHERE id=$1")
        .bind(episodes[0])
        .fetch_one(&pool)
        .await
        .unwrap();
    let other = catalog::create_item(
        &mut pool.acquire().await.unwrap(),
        l.id,
        Item::Episode {
            season_id,
            number: 3,
        },
        "Three",
    )
    .await
    .unwrap();
    l.hint(&pool, other).await;
    let problems = l.problems(&pool).await;
    assert_eq!(
        problems,
        [Problem {
            relative_path: "Title/Disc.mkv".into(),
            reason: Reason::SonarrHint
        }]
    );
    let reason = problems[0].reason.to_string();
    assert!(reason.contains("Plex") && reason.contains("Sonarr"));
    assert_eq!(l.active(&pool).await, episodes);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn ambiguous_hints_and_conflicting_links_are_distinct_from_a_review_flag(pool: PgPool) {
    let l = Library::new(&pool, Service::Radarr).await;
    let mut db = pool.acquire().await.unwrap();
    let a = catalog::create_item(&mut db, l.id, Item::Movie, "One")
        .await
        .unwrap();
    let b = catalog::create_item(&mut db, l.id, Item::Movie, "Two")
        .await
        .unwrap();
    l.hint(&pool, a).await;
    l.hint(&pool, b).await;
    assert_eq!(l.problems(&pool).await[0].reason, Reason::PlexAmbiguous);
    for (item, cut) in [(a, "Short"), (a, "Long")] {
        let edition = catalog::edition(&mut db, item, cut).await.unwrap();
        catalog::link_file(&mut db, edition, l.file).await.unwrap();
    }
    assert!(l.problems(&pool).await.is_empty());
    sqlx::query("UPDATE media_files SET needs_review=true WHERE id=$1")
        .bind(l.file)
        .execute(&mut *db)
        .await
        .unwrap();
    assert_eq!(l.problems(&pool).await[0].reason, Reason::Review);
    let edition = catalog::edition(&mut db, b, "Short").await.unwrap();
    catalog::link_file(&mut db, edition, l.file).await.unwrap();
    assert_eq!(l.problems(&pool).await[0].reason, Reason::DifferentMovies);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn conflicting_movie_links_show_that_radarr_is_authoritative(pool: PgPool) {
    let l = Library::new(&pool, Service::Radarr).await;
    let mut db = pool.acquire().await.unwrap();
    let movie = catalog::create_item(&mut db, l.id, Item::Movie, "Previous")
        .await
        .unwrap();
    let edition = catalog::edition(&mut db, movie, "Theatrical")
        .await
        .unwrap();
    catalog::link_file(&mut db, edition, l.file).await.unwrap();
    l.import_movie(&pool).await;
    let problems = l.problems(&pool).await;
    assert_eq!(problems.len(), 1);
    assert!(
        problems[0].reason.to_string().contains("Radarr"),
        "{problems:?}"
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn episodes_from_different_series_are_a_conflict(pool: PgPool) {
    let l = Library::new(&pool, Service::Sonarr).await;
    let mut db = pool.acquire().await.unwrap();
    for name in ["North", "South"] {
        let series_id = catalog::create_item(&mut db, l.id, Item::Series, name)
            .await
            .unwrap();
        let season_id = catalog::create_item(
            &mut db,
            l.id,
            Item::Season {
                series_id,
                number: 1,
            },
            name,
        )
        .await
        .unwrap();
        let ep = catalog::create_item(
            &mut db,
            l.id,
            Item::Episode {
                season_id,
                number: 1,
            },
            name,
        )
        .await
        .unwrap();
        let edition = catalog::edition(&mut db, ep, "Episode").await.unwrap();
        catalog::link_file(&mut db, edition, l.file).await.unwrap();
    }
    assert_eq!(l.problems(&pool).await[0].reason, Reason::DifferentSeries);
    l.import_double_episode(&pool).await;
    let problems = l.problems(&pool).await;
    assert_eq!(problems.len(), 1);
    assert!(
        problems[0].reason.to_string().contains("Sonarr"),
        "{problems:?}"
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn available_problems_are_scoped_sorted_and_counted_before_paging(pool: PgPool) {
    let l = Library::new(&pool, Service::Radarr).await;
    Library::new(&pool, Service::Sonarr).await;
    sqlx::query(
        "INSERT INTO media_files(library_id,root_id,relative_path,available)
         SELECT library_id,id,'Film ' || lpad(n::text,2,'0') || '.mkv',n>0
         FROM media_roots CROSS JOIN generate_series(0,50) n WHERE library_id=$1",
    )
    .bind(l.id)
    .execute(&pool)
    .await
    .unwrap();
    let first = page(&pool, l.actor, l.id, 0).await.unwrap();
    assert_eq!(first.total, 51);
    assert_eq!(first.items.len(), 50);
    assert_eq!(first.items[0].relative_path, "Film 01.mkv");
    assert_eq!(first.items[49].relative_path, "Film 50.mkv");
    let last = page(&pool, l.actor, l.id, 50).await.unwrap();
    assert_eq!(
        last.items,
        [Problem {
            relative_path: "Title/Disc.mkv".into(),
            reason: Reason::Unassigned
        }]
    );
    let end = page(&pool, l.actor, l.id, 51).await.unwrap();
    assert_eq!(end.total, 51);
    assert!(end.items.is_empty());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_enabled_admins_can_inspect_problems_and_detect_a_missing_library(pool: PgPool) {
    let l = Library::new(&pool, Service::Radarr).await;
    let user = accounts::create_pending_user(&pool, l.actor, "Reader")
        .await
        .unwrap();
    accounts::set_grant(&pool, l.actor, user, l.id, true)
        .await
        .unwrap();
    for id in [l.id, Uuid::nil()] {
        assert!(matches!(
            page(&pool, user, id, 0).await,
            Err(AccountError::Forbidden)
        ));
    }
    assert!(matches!(
        page(&pool, l.actor, Uuid::nil(), 0).await,
        Err(AccountError::NotFound)
    ));
    assert!(matches!(
        page(&pool, l.actor, l.id, -1).await,
        Err(AccountError::Invalid)
    ));
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(l.actor)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        page(&pool, l.actor, l.id, 0).await,
        Err(AccountError::Forbidden)
    ));
}
