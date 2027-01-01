// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts,
    artwork::{
        self, Error,
        Kind::{Backdrop, Primary},
        Provider::{Tmdb, Tvdb},
    },
    catalog,
};
use sqlx::PgPool;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

// Original 1x1 baseline grayscale JPEG (ITU-T T.81, Annexes B, C, F).
// One-bit codes for DC category one and EOB. Vary only the DC sign.
fn jpeg(bright: bool) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
    bytes.extend([128; 64]);
    bytes.extend([0xff, 0xc0, 0, 11, 8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
    bytes.extend([0xff, 0xc4, 0, 38]);
    for (table, symbol) in [(0, 1), (0x10, 0)] {
        bytes.extend([table, 1]);
        bytes.extend([0; 15]);
        bytes.push(symbol);
    }
    bytes.extend([0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0]);
    bytes.extend([if bright { 0x5f } else { 0x1f }, 0xff, 0xd9]);
    bytes
}

struct Movie {
    admin: Uuid,
    item: Uuid,
    file: Uuid,
}

async fn setup(pool: &PgPool) -> TestResult<Movie> {
    let admin = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES('Robin','admin',true) RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES('Cinema','movies') RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    let mut db = pool.acquire().await?;
    let root = catalog::register_root(&mut db, library, "/synthetic").await?;
    let item = catalog::create_item(&mut db, library, catalog::Item::Movie, "Amber").await?;
    let edition = catalog::edition(&mut db, item, "Original").await?;
    let file = Uuid::new_v4();
    catalog::save_file(&mut db, library, root, file, "Amber.mp4").await?;
    catalog::link_file(&mut db, edition, file).await?;
    Ok(Movie { admin, item, file })
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn locked_image_keeps_its_bytes_and_tag_until_unlock_reveals_latest_refresh(
    pool: PgPool,
) -> TestResult {
    let Movie { admin, item, .. } = setup(&pool).await?;
    let read = async |kind| {
        artwork::get(&pool, admin, item, kind, true)
            .await
            .unwrap()
            .unwrap()
    };
    artwork::ingest(&pool, admin, item, Primary, Tmdb, "first", &jpeg(false)).await?;
    let tag = read(Primary).await.tag;
    artwork::lock(&pool, admin, item, Primary, tag).await?;
    let locked = read(Primary).await;
    assert_eq!(locked.source, "manual");
    assert_eq!(locked.asset, None);
    assert_eq!(locked.tag, tag);
    artwork::ingest(&pool, admin, item, Primary, Tmdb, "second", &jpeg(true)).await?;
    artwork::ingest(&pool, admin, item, Backdrop, Tvdb, "sky", &jpeg(true)).await?;
    artwork::lock(&pool, admin, item, Primary, tag).await?;
    let refreshed = read(Primary).await;
    assert_eq!(refreshed.data, Some(jpeg(false)));
    assert_eq!(refreshed.tag, tag);
    assert_eq!(refreshed.updated_at, locked.updated_at);
    assert_eq!(read(Backdrop).await.source, "tvdb");

    artwork::unlock(&pool, admin, item, Primary).await?;
    let latest = read(Primary).await;
    assert_eq!(latest.source, "tmdb");
    assert_eq!(latest.asset.as_deref(), Some("second"));
    assert_eq!(latest.data, Some(jpeg(true)));
    assert_ne!(latest.tag, tag);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_enabled_admins_can_lock_the_current_visible_selection(pool: PgPool) -> TestResult {
    let Movie { admin, item, file } = setup(&pool).await?;
    let viewer = accounts::create_pending_user(&pool, admin, "Lee").await?;
    artwork::ingest(&pool, admin, item, Backdrop, Tvdb, "first", &jpeg(false)).await?;
    let tag = artwork::get(&pool, admin, item, Backdrop, false)
        .await?
        .unwrap()
        .tag;
    let lock = async |actor, kind| artwork::lock(&pool, actor, item, kind, tag).await;
    assert_eq!(lock(viewer, Backdrop).await, Err(Error::Forbidden));
    assert_eq!(lock(admin, Primary).await, Err(Error::Invalid));
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(file)
        .execute(&pool)
        .await?;
    assert_eq!(lock(admin, Backdrop).await, Err(Error::Invalid));
    sqlx::query("UPDATE media_files SET available=true WHERE id=$1")
        .bind(file)
        .execute(&pool)
        .await?;
    // The old image still exists, but a higher-priority source now wins.
    artwork::ingest(&pool, admin, item, Backdrop, Tmdb, "second", &jpeg(true)).await?;
    assert_eq!(lock(admin, Backdrop).await, Err(Error::Invalid));
    let current = artwork::get(&pool, admin, item, Backdrop, false)
        .await?
        .unwrap();
    assert_eq!(current.source, "tmdb");
    artwork::lock(&pool, admin, item, Backdrop, current.tag).await?;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(admin)
        .execute(&pool)
        .await?;
    assert_eq!(lock(admin, Backdrop).await, Err(Error::Forbidden));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn releasing_by_tag_preserves_a_newer_manual_selection(pool: PgPool) -> TestResult {
    let Movie { admin, item, .. } = setup(&pool).await?;
    let read = async || {
        artwork::get(&pool, admin, item, Primary, true)
            .await
            .unwrap()
            .unwrap()
    };
    artwork::ingest(&pool, admin, item, Primary, Tmdb, "cover", &jpeg(false)).await?;
    let first = read().await.tag;
    artwork::lock(&pool, admin, item, Primary, first).await?;
    artwork::select(&pool, admin, item, Primary, &jpeg(true)).await?;
    let current = read().await.tag;
    let release =
        async |actor, tag| artwork::unlock_if_current(&pool, actor, item, Primary, tag).await;
    let viewer = accounts::create_pending_user(&pool, admin, "Lee").await?;
    assert_eq!(release(viewer, current).await, Err(Error::Forbidden));
    assert_eq!(release(admin, first).await, Err(Error::Invalid));
    assert_eq!(read().await.tag, current);
    release(admin, current).await?;
    assert_eq!(read().await.tag, first);
    assert_eq!(release(admin, first).await, Err(Error::Invalid));
    artwork::unlock(&pool, admin, item, Primary).await?;
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn pending_refresh_invalidates_the_form_tag_before_locking(pool: PgPool) -> TestResult {
    let Movie { admin, item, .. } = setup(&pool).await?;
    artwork::ingest(&pool, admin, item, Primary, Tmdb, "first", &jpeg(false)).await?;
    let tag = artwork::get(&pool, admin, item, Primary, false)
        .await?
        .unwrap()
        .tag;

    // Hold an ordinary ingest open after replacing the provider image.
    let mut refresh = pool.begin().await?;
    sqlx::query("SELECT id FROM items WHERE id=$1 FOR KEY SHARE")
        .bind(item)
        .fetch_one(&mut *refresh)
        .await?;
    sqlx::query("UPDATE item_artwork SET tag=DEFAULT, data=$2 WHERE item_id=$1 AND source='tmdb'")
        .bind(item)
        .bind(jpeg(true))
        .execute(&mut *refresh)
        .await?;
    let waiting = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM pg_locks WHERE NOT granted
             AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",
        )
        .fetch_one(&mut *refresh)
        .await
        .unwrap()
        {
            tokio::task::yield_now().await;
        }
    };
    let mut attempt = std::pin::pin!(artwork::lock(&pool, admin, item, Primary, tag));
    tokio::select! {
        result = &mut attempt => panic!("lock returned before refresh committed: {result:?}"),
        () = waiting => (),
        () = tokio::time::sleep(std::time::Duration::from_secs(8)) => panic!("lock never reached refresh"),
    }
    refresh.commit().await?;
    assert_eq!(attempt.await, Err(Error::Invalid));
    let image = artwork::get(&pool, admin, item, Primary, true)
        .await?
        .unwrap();
    assert_eq!(image.source, "tmdb");
    assert_eq!(image.data, Some(jpeg(true)));
    assert_ne!(image.tag, tag);
    Ok(())
}
