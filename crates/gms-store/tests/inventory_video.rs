// SPDX-License-Identifier: AGPL-3.0-or-later

//! #55. Seerr 3.5.2 requests MediaSources for Jellyfin 12.4.0 items.
//! The stream index belongs to the whole file, including non-video tracks.

use gms_store::{
    api_keys::{self, Key, MasterKey},
    catalog::{self, Item},
    inventory::video::sources,
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

async fn library(db: &mut PgConnection, kind: &str) -> sqlx::Result<Uuid> {
    sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ($1,$1) RETURNING id")
        .bind(kind)
        .fetch_one(db)
        .await
}

async fn grant(pool: &PgPool, library: Uuid) -> TestResult<(Uuid, Key)> {
    let actor = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ('Robin','admin',true) RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    let master = MasterKey::new([31; 32]);
    api_keys::create(pool, actor, &master, "Seerr").await?;
    let key = api_keys::list(pool, actor, &master).await?.pop().unwrap();
    api_keys::set_catalog_libraries(pool, actor, key.id, &[library]).await?;
    Ok((actor, key))
}

async fn attach(
    db: &mut PgConnection,
    library: Uuid,
    item: Uuid,
    number: u128,
    path: &str,
) -> sqlx::Result<Uuid> {
    let root = catalog::register_root(db, library, &format!("/media/{library}")).await?;
    let cut = catalog::edition(db, item, &format!("Cut {number}")).await?;
    let file = Uuid::from_u128(number);
    catalog::save_file(db, library, root, file, path).await?;
    catalog::link_file(db, cut, file).await?;
    Ok(file)
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn editions_keep_each_enabled_video_once_with_its_file_index(pool: PgPool) -> TestResult {
    let mut db = pool.acquire().await?;
    let library = library(&mut db, "movies").await?;
    let movie = catalog::create_item(&mut db, library, Item::Movie, "Amber").await?;
    let mkv = attach(&mut db, library, movie, 2, "Amber/Long.MKV").await?;
    let mp4 = attach(&mut db, library, movie, 1, "Amber/Short.mp4").await?;
    let cut = catalog::edition(&mut db, movie, "Cut 2").await?;
    catalog::link_file(&mut db, cut, mp4).await?;
    sqlx::query(
        "INSERT INTO tracks(file_id,number,kind,codec,width,height,enabled) VALUES
         ($1,7,'video','avc1',1920,1080,true), ($1,2,'audio','mp4a',NULL,NULL,true),
         ($1,4,'video','avc1',320,180,false), ($1,8,'subtitle','tx3g',NULL,NULL,true),
         ($1,10,'video',NULL,4294967295,NULL,NULL),
         ($2,9,'video','V_MPEGH/ISO/HEVC',3840,2160,true)",
    )
    .bind(mp4)
    .bind(mkv)
    .execute(&mut *db)
    .await?;
    drop(db);

    let (_, key) = grant(&pool, library).await?;
    let rows = sources(&pool, key.id, &[movie, movie]).await?;
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.item_id == movie));
    for (row, (file, index, codec, width, height, container)) in rows.iter().zip([
        (mp4, 2, Some("avc1"), Some(1920), Some(1080), "mp4"),
        (mp4, 4, None, None, None, "mp4"),
        (
            mkv,
            0,
            Some("V_MPEGH/ISO/HEVC"),
            Some(3840),
            Some(2160),
            "mkv",
        ),
    ]) {
        assert_eq!((row.file_id, row.index), (file, index));
        assert_eq!(row.codec.as_deref(), codec);
        assert_eq!((row.width, row.height), (width, height));
        assert_eq!(row.container.as_deref(), Some(container));
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_shared_file_still_belongs_to_each_requested_episode(pool: PgPool) -> TestResult {
    let mut db = pool.acquire().await?;
    let library = library(&mut db, "shows").await?;
    let series_id = catalog::create_item(&mut db, library, Item::Series, "Island").await?;
    let season_id = catalog::create_item(
        &mut db,
        library,
        Item::Season {
            series_id,
            number: 1,
        },
        "First",
    )
    .await?;
    let first = catalog::create_item(
        &mut db,
        library,
        Item::Episode {
            season_id,
            number: 3,
        },
        "Night",
    )
    .await?;
    let second = catalog::create_item(
        &mut db,
        library,
        Item::Episode {
            season_id,
            number: 4,
        },
        "Morning",
    )
    .await?;
    let file = attach(&mut db, library, first, 3, "Island/S01E03-E04.mkv").await?;
    let cut = catalog::edition(&mut db, second, "Standard").await?;
    catalog::link_file(&mut db, cut, file).await?;
    sqlx::query("INSERT INTO tracks(file_id,number,kind) VALUES ($1,1,'video')")
        .bind(file)
        .execute(&mut *db)
        .await?;
    drop(db);

    let (_, key) = grant(&pool, library).await?;
    let ids = [second, season_id, first, series_id, second];
    let rows = sources(&pool, key.id, &ids).await?;
    assert_eq!(
        rows.iter()
            .map(|r| (r.item_id, r.file_id, r.index))
            .collect::<Vec<_>>(),
        [(second, file, 0), (first, file, 0)]
    );
    assert!(
        sources(&pool, key.id, &[series_id, season_id])
            .await?
            .is_empty()
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn current_grants_and_active_file_links_are_required_on_every_read(
    pool: PgPool,
) -> TestResult {
    let mut db = pool.acquire().await?;
    let shown = library(&mut db, "movies").await?;
    let hidden = library(&mut db, "movies").await?;
    let requested = catalog::create_item(&mut db, shown, Item::Movie, "River").await?;
    let unrequested = catalog::create_item(&mut db, shown, Item::Movie, "Ocean").await?;
    let private = catalog::create_item(&mut db, hidden, Item::Movie, "Mountain").await?;
    let active = attach(&mut db, shown, requested, 1, "River/Feature.unknown").await?;
    let retired = attach(&mut db, shown, requested, 2, "River/Retired.mkv").await?;
    let offline = attach(&mut db, shown, requested, 3, "River/Offline.mkv").await?;
    let review = attach(&mut db, shown, requested, 4, "River/Review.mp4").await?;
    attach(&mut db, shown, unrequested, 5, "Ocean.mkv").await?;
    attach(&mut db, hidden, private, 6, "Mountain.mp4").await?;
    sqlx::query("INSERT INTO tracks(file_id,number,kind) SELECT id,1,'video' FROM media_files")
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE edition_files SET retired=true WHERE file_id=$1")
        .bind(retired)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(offline)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE media_files SET needs_review=true WHERE id=$1")
        .bind(review)
        .execute(&mut *db)
        .await?;
    drop(db);

    let (actor, key) = grant(&pool, shown).await?;
    let ids = [private, requested, Uuid::nil()];
    let rows = sources(&pool, key.id, &ids).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].item_id, rows[0].file_id), (requested, active));
    assert_eq!(rows[0].container, None);
    assert!(sources(&pool, key.id, &[]).await?.is_empty());
    api_keys::set_catalog_libraries(&pool, actor, key.id, &[]).await?;
    assert!(sources(&pool, key.id, &ids).await?.is_empty());
    api_keys::set_catalog_libraries(&pool, actor, key.id, &[hidden]).await?;
    assert_eq!(sources(&pool, key.id, &ids).await?[0].item_id, private);
    api_keys::revoke(&pool, actor, &key.token).await?;
    assert!(sources(&pool, key.id, &ids).await?.is_empty());
    Ok(())
}
