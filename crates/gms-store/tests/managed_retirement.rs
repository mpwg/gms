// SPDX-License-Identifier: AGPL-3.0-or-later

//! #8. Upgrade GMS 0022 catalog links and retire one episode of a shared
//! file. Synthetic Sonarr 4.0.20.3014 API v3 arrays follow contracts/arr.md.

use std::fs;

use gms_store::{
    accounts,
    catalog::{self, ExternalId, Item, ItemKind},
    managed::{self, Service},
    progress::{self, Event, Playback},
    scan::scan_root,
    sessions::{self, Device, Session},
};
use sqlx::{PgPool, migrate::Migrator};
use tempfile::TempDir;
use uuid::Uuid;

mod legacy_login;

static MIGRATIONS: Migrator = sqlx::migrate!();
const MINUTE: i64 = 600_000_000;

// Matroska v4 with track 1, two-channel Opus and no declared duration.
const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
                  \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
                  \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
                  \xe1\x83\x9f\x81\x02";

struct Library {
    actor: Uuid,
    id: Uuid,
    instance: Uuid,
    _dir: TempDir,
}

async fn setup(pool: &PgPool, service: Service, files: &[&str]) -> Library {
    let actor = accounts::setup_admin(pool, "Operator", "fixture".into())
        .await
        .unwrap();
    let kind = match service {
        Service::Radarr => "movies",
        Service::Sonarr => "shows",
    };
    let id = sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ('Test',$1) RETURNING id")
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("Wave")).unwrap();
    for file in files {
        fs::write(dir.path().join("Wave").join(file), MKV).unwrap();
    }
    let local = dir.path().canonicalize().unwrap();
    let root = catalog::register_root(
        &mut pool.acquire().await.unwrap(),
        id,
        local.to_str().unwrap(),
    )
    .await
    .unwrap();
    scan_root(pool, actor, root).await.unwrap();
    let instance = managed::register(pool, actor, id, service).await.unwrap();
    managed::map_root(pool, actor, instance, "/media", root)
        .await
        .unwrap();
    Library {
        actor,
        id,
        instance,
        _dir: dir,
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_retires_only_the_displaced_managed_link(pool: PgPool) -> sqlx::Result<()> {
    MIGRATIONS.run_to(22, &pool).await?;
    let lib = setup(&pool, Service::Radarr, &["A.mkv", "B.mkv", "Manual.mkv"]).await;
    let login = legacy_login::insert(&pool, lib.actor, "tv", "TV").await;
    let mut db = pool.acquire().await?;
    let files: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM media_files WHERE library_id=$1 ORDER BY relative_path")
            .bind(lib.id)
            .fetch_all(&mut *db)
            .await?;
    let [a, b, manual]: [Uuid; 3] = files.try_into().unwrap();
    let movie = catalog::create_item(&mut db, lib.id, Item::Movie, "Wave").await?;
    let other = catalog::create_item(&mut db, lib.id, Item::Movie, "Other").await?;
    catalog::save_external_id(
        &mut db,
        movie,
        ExternalId {
            source: "radarr",
            instance: &lib.instance.simple().to_string(),
            kind: ItemKind::Movie,
            value: "7",
        },
    )
    .await?;
    let name_a = format!("Source {}", a.simple());
    let old = catalog::edition(&mut db, movie, &name_a).await?;
    let current = catalog::edition(&mut db, movie, &format!("Source {}", b.simple())).await?;
    let custom = catalog::edition(&mut db, movie, "Manual").await?;
    let independent = catalog::edition(&mut db, other, &name_a).await?;
    // Schema 0022 retained both links on replacement. Only B is authoritative.
    for (edition, file) in [(old, a), (current, b), (custom, manual), (independent, a)] {
        sqlx::query("INSERT INTO edition_files(library_id,edition_id,file_id) VALUES ($1,$2,$3)")
            .bind(lib.id)
            .bind(edition)
            .bind(file)
            .execute(&mut *db)
            .await?;
    }
    sqlx::query(
        "INSERT INTO managed_sources(library_id,instance_id,item_id,edition_id,file_id,remote_file_id)
         VALUES ($1,$2,$3,$4,$5,82)",
    )
    .bind(lib.id)
    .bind(lib.instance)
    .bind(movie)
    .bind(current)
    .bind(b)
    .execute(&mut *db)
    .await?;
    for (item, edition, minutes) in [(movie, old, 10), (other, independent, 12)] {
        sqlx::query(
            "INSERT INTO playback_sessions(user_id,session_id,item_id,edition_id,file_id,state,
                                           position_ticks,confirmation)
             VALUES ($1,$2,$3,$4,$5,'stopped',$6,nextval('playback_confirmation'))",
        )
        .bind(lib.actor)
        .bind(login.id)
        .bind(item)
        .bind(edition)
        .bind(a)
        .bind(minutes * MINUTE)
        .execute(&mut *db)
        .await?;
    }
    drop(db);

    MIGRATIONS.run_to(23, &pool).await?;
    let mut db = pool.acquire().await?;
    let choices = catalog::choices(&mut db, lib.id, movie).await?;
    let selected: Vec<_> = choices.iter().map(|c| (c.edition_id, c.file_id)).collect();
    assert_eq!(selected, [(custom, manual), (current, b)]);
    let unrelated = catalog::choices(&mut db, lib.id, other).await?;
    assert_eq!(unrelated.len(), 1);
    assert_eq!(unrelated[0].edition_id, independent);
    let saved: i64 =
        sqlx::query_scalar("SELECT position_ticks FROM playback_sessions WHERE edition_id=$1")
            .bind(old)
            .fetch_one(&mut *db)
            .await?;
    assert_eq!(saved, 10 * MINUTE);
    drop(db);
    let resume = progress::resume(&pool, lib.actor).await?;
    assert_eq!(resume.len(), 1);
    assert_eq!(resume[0].item_id, other);
    assert_eq!(resume[0].position_ticks, 12 * MINUTE);
    MIGRATIONS.run(&pool).await?;
    login.assert_upgraded(&pool, &[]).await;
    Ok(())
}

async fn start(
    pool: &PgPool,
    lib: &Library,
    session: &Session,
    value: &str,
    ticks: i64,
) -> Playback {
    let actor = lib.actor;
    let item = catalog::find_item(
        &mut pool.acquire().await.unwrap(),
        lib.id,
        ExternalId {
            source: "sonarr",
            instance: &lib.instance.simple().to_string(),
            kind: ItemKind::Episode,
            value,
        },
    )
    .await
    .unwrap()
    .unwrap();
    let file_id = catalog::choices(&mut pool.acquire().await.unwrap(), lib.id, item)
        .await
        .unwrap()[0]
        .file_id;
    let play = Playback {
        actor,
        session_id: session.id,
        play_session_id: progress::reserve(pool, actor, session.id, item)
            .await
            .unwrap(),
        item_id: item,
        file_id,
    };
    for event in [Event::Start(Some(0)), Event::Progress(ticks)] {
        assert!(progress::report(pool, play, event).await.unwrap());
    }
    assert!(ping(pool, play).await);
    play
}

async fn ping(pool: &PgPool, play: Playback) -> bool {
    progress::ping(pool, play.actor, play.session_id, play.play_session_id)
        .await
        .unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn restoring_one_episode_does_not_revive_its_old_playback_or_stop_its_sibling(pool: PgPool) {
    let lib = setup(&pool, Service::Sonarr, &["Shared.mkv"]).await;
    let actor = lib.actor;
    let device = Device {
        id: "tv",
        name: "TV",
    };
    let session = sessions::authenticate(&pool, "Operator", "fixture".into(), device)
        .await
        .unwrap()
        .session;
    let series = br#"[{"id":7,"title":"Wave","path":"/media/Wave"}]"#;
    let files = br#"[{"id":81,"seriesId":7,"relativePath":"Shared.mkv"}]"#;
    let both = br#"[
        {"id":22,"seriesId":7,"seasonNumber":1,"episodeNumber":2,"title":"Two","episodeFileId":81},
        {"id":23,"seriesId":7,"seasonNumber":1,"episodeNumber":3,"title":"Three","episodeFileId":81}
    ]"#;
    let third_only = br#"[
        {"id":22,"seriesId":7,"seasonNumber":1,"episodeNumber":2,"title":"Two","episodeFileId":0,"hasFile":false},
        {"id":23,"seriesId":7,"seasonNumber":1,"episodeNumber":3,"title":"Three","episodeFileId":81}
    ]"#;
    let sync = async |episodes: &[u8]| {
        managed::sonarr(&pool, actor, lib.instance, series, episodes, files)
            .await
            .unwrap()
    };
    assert_eq!(sync(both).await.linked, 2);
    let two = start(&pool, &lib, &session, "22", 10 * MINUTE).await;
    let three = start(&pool, &lib, &session, "23", 12 * MINUTE).await;
    assert_eq!(two.file_id, three.file_id);
    assert_eq!(sync(third_only).await.absent, 1);
    assert!(!ping(&pool, two).await);
    assert!(ping(&pool, three).await);
    assert!(
        progress::last(&pool, actor, two.item_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        progress::report(&pool, three, Event::Progress(14 * MINUTE))
            .await
            .unwrap()
    );

    assert_eq!(sync(both).await.linked, 2);
    let stale_ping = ping(&pool, two).await;
    progress::report(&pool, two, Event::Stop(Some(23 * MINUTE)))
        .await
        .unwrap();
    let restored = progress::last(&pool, actor, two.item_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((stale_ping, restored.position_ticks), (false, 10 * MINUTE));
    assert!(ping(&pool, three).await);
    let active = progress::last(&pool, actor, three.item_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(active.position_ticks, 14 * MINUTE);
}
