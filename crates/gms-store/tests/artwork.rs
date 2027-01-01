// SPDX-License-Identifier: AGPL-3.0-or-later

//! GMS #52 and #90. Synthetic provider responses exercise the artwork policy without
//! contacting any external service.

use gms_store::{
    accounts,
    artwork::{
        self, Error, Image, Import, Info,
        Kind::{self, Backdrop, Primary},
        Provider::{Fanart, Tmdb, Tvdb},
    },
    catalog::{self, Item, ItemKind},
    metadata,
    posters::{self, Format},
};
use sqlx::PgPool;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

// Original 1x1 grayscale PNG (3rd edition §§5, 11). The uncompressed
// scanline [0, gray] has Adler-32 components gray+2 and gray+1.
fn png(gray: u8) -> Vec<u8> {
    let mut image = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut data = b"IDAT\x78\x01\x01\x02\0\xfd\xff\0".to_vec();
    data.push(gray);
    data.extend((u16::from(gray) + 2).to_be_bytes());
    data.extend((u16::from(gray) + 1).to_be_bytes());
    for chunk in [
        b"IHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0".as_slice(),
        &data,
        b"IEND",
    ] {
        let mut crc = !0_u32;
        for &byte in chunk {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ if crc & 1 == 1 { 0xedb88320 } else { 0 };
            }
        }
        image.extend(((chunk.len() - 4) as u32).to_be_bytes());
        image.extend(chunk);
        image.extend((!crc).to_be_bytes());
    }
    image
}

struct Catalog {
    admin: Uuid,
    viewer: Uuid,
    library: Uuid,
    movie: Uuid,
    file: Uuid,
}

impl Catalog {
    async fn new(pool: &PgPool) -> TestResult<Self> {
        let admin = sqlx::query_scalar(
            "INSERT INTO users(username,role,enabled) VALUES('Robin','admin',true) RETURNING id",
        )
        .fetch_one(pool)
        .await?;
        let viewer = accounts::create_pending_user(pool, admin, "Lee").await?;
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES('Cinema','movies') RETURNING id",
        )
        .fetch_one(pool)
        .await?;
        accounts::set_grant(pool, admin, viewer, library, true).await?;
        let mut db = pool.acquire().await?;
        let dir = tempfile::tempdir()?;
        let root = catalog::register_root(&mut db, library, dir.path().to_str().unwrap()).await?;
        let movie = catalog::create_item(&mut db, library, catalog::Item::Movie, "Amber").await?;
        let edition = catalog::edition(&mut db, movie, "Original").await?;
        let file = Uuid::new_v4();
        catalog::save_file(&mut db, library, root, file, "Amber.mp4").await?;
        catalog::link_file(&mut db, edition, file).await?;
        drop(db);
        artwork::configure(pool, admin, library, &[Fanart, Tvdb, Tmdb]).await?;
        Ok(Self {
            admin,
            viewer,
            library,
            movie,
            file,
        })
    }

    async fn read(&self, pool: &PgPool, kind: Kind) -> Image {
        artwork::get(pool, self.viewer, self.movie, kind, true)
            .await
            .unwrap()
            .expect("an authorized viewer must see the selected image")
    }
}

fn check(image: &Image, source: &str, asset: Option<&str>, gray: u8) {
    assert_eq!(image.source, source);
    assert_eq!(image.asset.as_deref(), asset);
    assert!(matches!(image.format, Format::Png));
    assert_eq!(image.length, 70);
    assert_eq!(image.data.as_deref(), Some(png(gray).as_slice()));
    assert!(image.updated_at.ends_with('Z'));
    assert!(!image.tag.is_nil());
}

// ITU-T T.81, Annex B. Synthetic 1920x1080 framing with a placeholder scan.
const WIDE: &[u8] = b"\xff\xd8\xff\xc0\0\x0b\x08\x04\x38\x07\x80\x01\x01\x11\0\
                      \xff\xda\0\x08\x01\x01\0\0\x3f\0\x3f\xff\xd9";

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn infos_distinguish_empty_visible_titles_from_denied_or_unavailable_titles(
    pool: PgPool,
) -> TestResult {
    let c = Catalog::new(&pool).await?;
    let read = async || artwork::infos(&pool, c.viewer, c.movie).await;
    assert_eq!(read().await?, Some(vec![]));
    artwork::ingest(&pool, c.admin, c.movie, Primary, Tmdb, "cover", &png(4)).await?;
    let tag = c.read(&pool, Primary).await.tag;
    assert_eq!(
        read().await?,
        Some(vec![Info {
            tag,
            kind: Primary,
            width: 1,
            height: 1,
            size: 70,
        }])
    );
    accounts::set_grant(&pool, c.admin, c.viewer, c.library, false).await?;
    assert_eq!(read().await?, None);
    accounts::set_grant(&pool, c.admin, c.viewer, c.library, true).await?;
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(c.file)
        .execute(&pool)
        .await?;
    assert_eq!(read().await?, None);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn infos_list_only_selected_images_in_primary_then_backdrop_order(
    pool: PgPool,
) -> TestResult {
    let c = Catalog::new(&pool).await?;
    let read = async || artwork::infos(&pool, c.viewer, c.movie).await;
    artwork::ingest(&pool, c.admin, c.movie, Backdrop, Fanart, "sky", WIDE).await?;
    artwork::ingest(&pool, c.admin, c.movie, Primary, Tmdb, "poster", WIDE).await?;
    let backdrop = Info {
        tag: c.read(&pool, Backdrop).await.tag,
        kind: Backdrop,
        width: 1920,
        height: 1080,
        size: 28,
    };
    let provider = Info {
        tag: c.read(&pool, Primary).await.tag,
        kind: Primary,
        ..backdrop
    };
    artwork::select(&pool, c.admin, c.movie, Primary, &png(10)).await?;
    let manual = Info {
        tag: c.read(&pool, Primary).await.tag,
        kind: Primary,
        width: 1,
        height: 1,
        size: 70,
    };
    assert_eq!(read().await?, Some(vec![manual, backdrop]));
    artwork::unlock(&pool, c.admin, c.movie, Primary).await?;
    assert_eq!(read().await?, Some(vec![provider, backdrop]));
    artwork::configure(&pool, c.admin, c.library, &[Tvdb]).await?;
    assert_eq!(read().await?, Some(vec![]));
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn infos_read_legacy_dimensions_and_skip_only_unreadable_images(pool: PgPool) -> TestResult {
    let migrations = sqlx::migrate!();
    migrations.run_to(42, &pool).await?;
    let c = Catalog::new(&pool).await?;
    let tag = sqlx::query_scalar(
        "INSERT INTO item_artwork(item_id,kind,source,asset,format,data)
         VALUES($1,'primary','tmdb','cover','jpeg',$2) RETURNING tag",
    )
    .bind(c.movie)
    .bind(WIDE)
    .fetch_one(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO item_artwork(item_id,kind,format,data)
         VALUES($1,'backdrop','png',decode('89504e470d0a1a0a','hex'))",
    )
    .bind(c.movie)
    .execute(&pool)
    .await?;
    migrations.run(&pool).await?;
    assert_eq!(
        stored_dimensions(&pool, c.movie, Primary, "tmdb").await?,
        None
    );
    let before = c.read(&pool, Primary).await;
    let expected = Info {
        tag,
        kind: Primary,
        width: 1920,
        height: 1080,
        size: 28,
    };
    assert_eq!(
        artwork::infos(&pool, c.viewer, c.movie).await?,
        Some(vec![expected])
    );
    artwork::lock(&pool, c.admin, c.movie, Primary, tag).await?;
    assert_eq!(c.read(&pool, Primary).await.tag, tag);
    assert_eq!(
        stored_dimensions(&pool, c.movie, Primary, "manual").await?,
        Some((1920, 1080))
    );
    artwork::unlock(&pool, c.admin, c.movie, Primary).await?;
    artwork::ingest(&pool, c.admin, c.movie, Primary, Tmdb, "cover", WIDE).await?;
    let refreshed = c.read(&pool, Primary).await;
    assert_eq!(refreshed.tag, tag);
    assert_eq!(refreshed.updated_at, before.updated_at);
    assert_eq!(
        stored_dimensions(&pool, c.movie, Primary, "tmdb").await?,
        Some((1920, 1080))
    );
    Ok(())
}

async fn stored_dimensions(
    pool: &PgPool,
    movie: Uuid,
    kind: Kind,
    source: &str,
) -> sqlx::Result<Option<(i32, i32)>> {
    sqlx::query_as(
        "SELECT width,height FROM item_artwork
         WHERE item_id=$1 AND kind=$2 AND source=$3 AND width IS NOT NULL",
    )
    .bind(movie)
    .bind(kind)
    .bind(source)
    .fetch_optional(pool)
    .await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn image_imports_replacements_and_locks_persist_dimensions(pool: PgPool) -> TestResult {
    let c = Catalog::new(&pool).await?;
    let size = async |kind, source: &str| stored_dimensions(&pool, c.movie, kind, source).await;
    posters::save(&mut *pool.acquire().await?, c.movie, WIDE).await?;
    assert_eq!(size(Primary, "manual").await?, Some((1920, 1080)));
    artwork::select(&pool, c.admin, c.movie, Primary, &png(1)).await?;
    assert_eq!(size(Primary, "manual").await?, Some((1, 1)));
    artwork::ingest(&pool, c.admin, c.movie, Backdrop, Fanart, "sky", &png(2)).await?;
    assert_eq!(size(Backdrop, "fanart").await?, Some((1, 1)));
    artwork::ingest(&pool, c.admin, c.movie, Backdrop, Fanart, "sky", WIDE).await?;
    assert_eq!(size(Backdrop, "fanart").await?, Some((1920, 1080)));
    let tag = c.read(&pool, Backdrop).await.tag;
    artwork::lock(&pool, c.admin, c.movie, Backdrop, tag).await?;
    assert_eq!(size(Backdrop, "manual").await?, Some((1920, 1080)));
    Ok(())
}

async fn identify(
    pool: &PgPool,
    item: Uuid,
    kind: ItemKind,
    source: &str,
    value: &str,
) -> sqlx::Result<()> {
    catalog::save_external_id(
        &mut *pool.acquire().await?,
        item,
        catalog::ExternalId {
            source,
            instance: "local",
            kind,
            value,
        },
    )
    .await?;
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn identified_image_refresh_rechecks_the_current_id_and_preserves_the_previous_image(
    pool: PgPool,
) -> TestResult {
    let c = Catalog::new(&pool).await?;
    let import = async |actor, provider, id, gray| {
        artwork::ingest_identified(
            &pool,
            actor,
            c.movie,
            provider,
            id,
            Import {
                kind: Primary,
                asset: "cover",
                bytes: &png(gray),
            },
        )
        .await
    };
    identify(&pool, c.movie, ItemKind::Movie, "tvdb", "80").await?;
    assert_eq!(import(c.admin, Fanart, 80, 10).await, Err(Error::Invalid));
    assert_eq!(import(c.admin, Tmdb, 80, 10).await, Err(Error::Invalid));
    identify(&pool, c.movie, ItemKind::Movie, "TmDb", "42").await?;
    assert_eq!(import(c.viewer, Tmdb, 42, 10).await, Err(Error::Forbidden));
    import(c.admin, Tmdb, 42, 20).await?;
    check(&c.read(&pool, Primary).await, "tmdb", Some("cover"), 20);
    import(c.admin, Tvdb, 80, 30).await?;
    check(&c.read(&pool, Primary).await, "tvdb", Some("cover"), 30);
    let lookup = metadata::target(&pool, c.admin, c.movie, metadata::Provider::Tmdb).await?;
    import(c.admin, Fanart, lookup.id, 40).await?;
    let first = c.read(&pool, Primary).await;
    check(&first, "fanart", Some("cover"), 40);
    sqlx::query("UPDATE external_ids SET external_id='43' WHERE item_id=$1 AND source='TmDb'")
        .bind(c.movie)
        .execute(&pool)
        .await?;
    for (provider, id) in [
        (Tmdb, lookup.id),
        (Fanart, lookup.id),
        (Fanart, 80),
        (Tvdb, 43),
    ] {
        assert_eq!(import(c.admin, provider, id, 50).await, Err(Error::Invalid));
    }
    identify(&pool, c.movie, ItemKind::Movie, "tmdb", "44").await?;
    for id in [43, 44] {
        assert_eq!(import(c.admin, Fanart, id, 50).await, Err(Error::Invalid));
    }
    let after = c.read(&pool, Primary).await;
    check(&after, "fanart", Some("cover"), 40);
    assert_eq!(after.tag, first.tag);
    assert_eq!(after.updated_at, first.updated_at);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn identified_fanart_for_shows_accepts_only_the_series_tvdb_id(pool: PgPool) -> TestResult {
    let c = Catalog::new(&pool).await?;
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(kind,name) VALUES('shows','Series') RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    let mut db = pool.acquire().await?;
    let show = catalog::create_item(&mut db, library, Item::Series, "Wave").await?;
    let season = catalog::create_item(
        &mut db,
        library,
        Item::Season {
            series_id: show,
            number: 1,
        },
        "First",
    )
    .await?;
    let episode = catalog::create_item(
        &mut db,
        library,
        Item::Episode {
            season_id: season,
            number: 1,
        },
        "Pilot",
    )
    .await?;
    drop(db);
    let import = async |item, id| {
        artwork::ingest_identified(
            &pool,
            c.admin,
            item,
            Fanart,
            id,
            Import {
                kind: Backdrop,
                asset: "sea",
                bytes: &png(25),
            },
        )
        .await
    };
    identify(&pool, show, ItemKind::Series, "tmdb", "50").await?;
    assert_eq!(import(show, 50).await, Err(Error::Invalid));
    identify(&pool, show, ItemKind::Series, "tvdb", "51").await?;
    import(show, 51).await?;
    for (item, kind, value) in [
        (season, ItemKind::Season, "52"),
        (episode, ItemKind::Episode, "53"),
    ] {
        identify(&pool, item, kind, "tvdb", value).await?;
        let target = metadata::target(&pool, c.admin, item, metadata::Provider::Tvdb).await?;
        assert_eq!(target.kind, kind);
        assert_eq!(import(item, target.id).await, Err(Error::Invalid));
        assert_eq!(import(item, 51).await, Err(Error::Invalid));
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn artwork_priority_is_independent_of_text_and_resolved_per_kind(pool: PgPool) -> TestResult {
    let c = Catalog::new(&pool).await?;
    metadata::configure(
        &pool,
        c.admin,
        c.library,
        "en",
        &[],
        &[metadata::Provider::Tmdb],
    )
    .await?;
    for (provider, value) in [
        (metadata::Provider::Tmdb, "Amber"),
        (metadata::Provider::Tvdb, "The voyage"),
    ] {
        metadata::ingest(
            &pool,
            c.admin,
            c.movie,
            provider,
            &[metadata::Translation {
                language: "en",
                field: metadata::Field::Title,
                value,
            }],
        )
        .await?;
    }
    for (kind, provider, asset, gray) in [
        (Primary, Tvdb, "cover", 10),
        (Primary, Tmdb, "poster", 20),
        (Backdrop, Fanart, "sky", 30),
        (Backdrop, Tvdb, "sea", 40),
    ] {
        artwork::ingest(&pool, c.admin, c.movie, kind, provider, asset, &png(gray)).await?;
    }
    let primary = c.read(&pool, Primary).await;
    let backdrop = c.read(&pool, Backdrop).await;
    check(&primary, "tvdb", Some("cover"), 10);
    check(&backdrop, "fanart", Some("sky"), 30);
    assert_ne!(primary.tag, backdrop.tag);
    artwork::configure(&pool, c.admin, c.library, &[Tmdb, Fanart]).await?;
    check(&c.read(&pool, Primary).await, "tmdb", Some("poster"), 20);
    assert_eq!(c.read(&pool, Backdrop).await.tag, backdrop.tag);
    artwork::configure(&pool, c.admin, c.library, &[Tvdb]).await?;
    assert_eq!(c.read(&pool, Primary).await.tag, primary.tag);
    check(&c.read(&pool, Backdrop).await, "tvdb", Some("sea"), 40);
    let text = metadata::fields(&pool, c.viewer, c.movie).await?;
    assert_eq!(text.len(), 1);
    assert_eq!(text[0].value, "Amber");
    assert_eq!(text[0].source, "tmdb");
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn manual_selection_survives_refresh_until_its_own_kind_is_released(
    pool: PgPool,
) -> TestResult {
    let c = Catalog::new(&pool).await?;
    artwork::ingest(&pool, c.admin, c.movie, Primary, Tmdb, "old", &png(1)).await?;
    let initial = c.read(&pool, Primary).await;
    artwork::select(&pool, c.admin, c.movie, Primary, &png(2)).await?;
    artwork::select(&pool, c.admin, c.movie, Backdrop, &png(3)).await?;
    let chosen = c.read(&pool, Primary).await;
    let backdrop = c.read(&pool, Backdrop).await;
    check(&chosen, "manual", None, 2);
    assert_ne!(chosen.tag, initial.tag);
    artwork::ingest(&pool, c.admin, c.movie, Primary, Tmdb, "new", &png(4)).await?;
    artwork::ingest(&pool, c.admin, c.movie, Backdrop, Fanart, "sky", &png(5)).await?;
    artwork::select(&pool, c.admin, c.movie, Primary, &png(2)).await?;
    assert_eq!(
        artwork::select(&pool, c.admin, c.movie, Primary, b"broken").await,
        Err(Error::Invalid)
    );
    let locked = c.read(&pool, Primary).await;
    check(&locked, "manual", None, 2);
    assert_eq!(locked.tag, chosen.tag);
    assert_eq!(locked.updated_at, chosen.updated_at);
    artwork::unlock(&pool, c.admin, c.movie, Primary).await?;
    let released = c.read(&pool, Primary).await;
    check(&released, "tmdb", Some("new"), 4);
    assert_ne!(released.tag, initial.tag);
    assert_ne!(released.tag, chosen.tag);
    let locked = c.read(&pool, Backdrop).await;
    check(&locked, "manual", None, 3);
    assert_eq!(locked.tag, backdrop.tag);
    artwork::unlock(&pool, c.admin, c.movie, Backdrop).await?;
    check(&c.read(&pool, Backdrop).await, "fanart", Some("sky"), 5);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_a_valid_content_change_gets_a_new_tag(pool: PgPool) -> TestResult {
    let c = Catalog::new(&pool).await?;
    let ingest = async |asset: &str, data: &[u8]| {
        artwork::ingest(&pool, c.admin, c.movie, Backdrop, Fanart, asset, data).await
    };
    let bytes = png(20);
    ingest("sky", &bytes).await?;
    let initial = c.read(&pool, Backdrop).await;
    let head = artwork::get(&pool, c.viewer, c.movie, Backdrop, false)
        .await?
        .unwrap();
    assert!(head.data.is_none());
    assert_eq!(head.tag, initial.tag);
    assert_eq!(head.length, 70);
    assert!(matches!(head.format, Format::Png));
    ingest("sky", &bytes).await?;
    assert_eq!(c.read(&pool, Backdrop).await.updated_at, initial.updated_at);
    let mut oversized = bytes.clone();
    oversized.resize(8 * 1024 * 1024 + 1, 0);
    for bad in [&bytes[..34], b"<svg/>", &oversized] {
        assert_eq!(ingest("broken", bad).await, Err(Error::Invalid));
    }
    let retained = c.read(&pool, Backdrop).await;
    check(&retained, "fanart", Some("sky"), 20);
    assert_eq!(retained.tag, initial.tag);
    assert_eq!(retained.updated_at, initial.updated_at);
    ingest("/sky.png", &bytes).await?;
    let renamed = c.read(&pool, Backdrop).await;
    check(&renamed, "fanart", Some("/sky.png"), 20);
    assert_eq!(renamed.tag, initial.tag);
    ingest("/sky.png", &png(70)).await?;
    let replaced = c.read(&pool, Backdrop).await;
    check(&replaced, "fanart", Some("/sky.png"), 70);
    assert_ne!(replaced.tag, renamed.tag);
    assert_ne!(replaced.updated_at, renamed.updated_at);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_asset_ids_and_policies_preserve_the_last_selection(pool: PgPool) -> TestResult {
    let c = Catalog::new(&pool).await?;
    let id = "a".repeat(512);
    artwork::ingest(&pool, c.admin, c.movie, Primary, Tmdb, &id, &png(11)).await?;
    for invalid in [
        "",
        " ",
        "a b",
        "a\0",
        "é",
        "a\n",
        "a\u{7f}",
        "https://example.test/a",
        "//example.test/a",
        "a?b",
        "a#b",
        "a=b",
        "a:b",
        "a\\b",
        "../a",
        "a/../b",
        "/./cover",
        ".",
        "..",
        &format!("{id}x"),
    ] {
        assert_eq!(
            artwork::ingest(&pool, c.admin, c.movie, Primary, Tmdb, invalid, &png(12)).await,
            Err(Error::Invalid),
            "{invalid:?}"
        );
    }
    for invalid in [&[][..], &[Fanart, Tvdb, Fanart]] {
        assert_eq!(
            artwork::configure(&pool, c.admin, c.library, invalid).await,
            Err(Error::Invalid)
        );
    }
    check(&c.read(&pool, Primary).await, "tmdb", Some(&id), 11);
    artwork::configure(&pool, c.admin, c.library, &[Tvdb]).await?;
    assert!(
        artwork::get(&pool, c.viewer, c.movie, Primary, true)
            .await?
            .is_none()
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_enabled_admins_write_and_only_available_items_reveal_images(
    pool: PgPool,
) -> TestResult {
    let c = Catalog::new(&pool).await?;
    artwork::select(&pool, c.admin, c.movie, Primary, &png(1)).await?;
    let deny_writes = async |actor| {
        let denied = Err(Error::Forbidden);
        assert_eq!(
            artwork::configure(&pool, actor, c.library, &[Tmdb]).await,
            denied
        );
        assert_eq!(
            artwork::unlock(&pool, actor, c.movie, Primary).await,
            denied
        );
        assert_eq!(
            artwork::select(&pool, actor, c.movie, Primary, &png(2)).await,
            denied
        );
        assert_eq!(
            artwork::ingest(&pool, actor, c.movie, Primary, Tvdb, "a", &png(2)).await,
            denied
        );
    };
    let deny_reads = async |actor| {
        for data in [false, true] {
            assert!(
                artwork::get(&pool, actor, c.movie, Primary, data)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    };
    deny_writes(c.viewer).await;
    check(&c.read(&pool, Primary).await, "manual", None, 1);
    accounts::set_grant(&pool, c.admin, c.viewer, c.library, false).await?;
    deny_reads(c.viewer).await;
    accounts::set_grant(&pool, c.admin, c.viewer, c.library, true).await?;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(c.admin)
        .execute(&pool)
        .await?;
    for actor in [c.admin, Uuid::new_v4()] {
        deny_reads(actor).await;
        deny_writes(actor).await;
    }
    check(&c.read(&pool, Primary).await, "manual", None, 1);
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(c.file)
        .execute(&pool)
        .await?;
    deny_reads(c.viewer).await;
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn unknown_write_targets_are_reported_without_revealing_data(pool: PgPool) -> TestResult {
    let c = Catalog::new(&pool).await?;
    let absent = Uuid::new_v4();
    assert!(
        artwork::get(&pool, c.admin, absent, Primary, true)
            .await?
            .is_none()
    );
    for result in [
        artwork::configure(&pool, c.admin, absent, &[Tmdb]).await,
        artwork::select(&pool, c.admin, absent, Primary, &png(1)).await,
        artwork::ingest(&pool, c.admin, absent, Primary, Tvdb, "cover", &png(2)).await,
        artwork::unlock(&pool, c.admin, absent, Primary).await,
    ] {
        assert_eq!(result, Err(Error::Invalid));
    }
    Ok(())
}
