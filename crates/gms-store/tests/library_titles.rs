// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{self, AccountError},
    artwork::{self, Kind::Primary, Provider::Fanart},
    catalog::{self, Item, ItemKind},
    library_titles::{Image, detail, title_page},
    metadata::{
        self,
        Field::{OriginalTitle, Overview, Tagline, Title},
        Provider::{Tmdb, Tvdb},
        Translation,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Catalog {
    admin: Uuid,
    library: Uuid,
    root: Uuid,
}

async fn setup(pool: &PgPool) -> TestResult<Catalog> {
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
    let root = catalog::register_root(&mut *pool.acquire().await?, library, "/synthetic").await?;
    Ok(Catalog {
        admin,
        library,
        root,
    })
}

impl Catalog {
    async fn movie(&self, pool: &PgPool, name: &str) -> TestResult<Uuid> {
        let mut db = pool.acquire().await?;
        let item = catalog::create_item(&mut db, self.library, Item::Movie, name).await?;
        let edition = catalog::edition(&mut db, item, "Original").await?;
        let file = Uuid::new_v4();
        catalog::save_file(
            &mut db,
            self.library,
            self.root,
            file,
            &format!("{file}.mp4"),
        )
        .await?;
        catalog::link_file(&mut db, edition, file).await?;
        Ok(item)
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reads_require_an_enabled_admin_and_an_available_item_in_the_requested_library(
    pool: PgPool,
) -> TestResult {
    let c = setup(&pool).await?;
    let item = c.movie(&pool, "Amber").await?;
    let other = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES('Other','movies') RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    let empty = title_page(&pool, c.admin, other, 0).await?;
    assert_eq!(empty.total, 0);
    assert!(empty.items.is_empty());
    assert!(matches!(
        title_page(&pool, c.admin, Uuid::nil(), 0).await,
        Err(AccountError::NotFound)
    ));
    assert!(matches!(
        detail(&pool, c.admin, other, item, "de").await,
        Err(AccountError::NotFound)
    ));
    let title = detail(&pool, c.admin, c.library, item, "de").await?;
    assert_eq!(title.title.id, item);
    assert_eq!(title.title.kind, ItemKind::Movie);
    assert!(title.fields.is_empty() && title.primary.is_none() && title.backdrop.is_none());
    let user = accounts::create_pending_user(&pool, c.admin, "Lee").await?;
    accounts::set_grant(&pool, c.admin, user, c.library, true).await?;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(c.admin)
        .execute(&pool)
        .await?;
    for actor in [user, c.admin, Uuid::nil()] {
        for library in [c.library, Uuid::nil()] {
            assert!(matches!(
                title_page(&pool, actor, library, 0).await,
                Err(AccountError::Forbidden)
            ));
            assert!(matches!(
                detail(&pool, actor, library, item, "de").await,
                Err(AccountError::Forbidden)
            ));
        }
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn title_pages_are_bounded_and_stable_across_equal_names_and_empty_pages(
    pool: PgPool,
) -> TestResult {
    let c = setup(&pool).await?;
    let mut ids = Vec::new();
    for _ in 0..51 {
        ids.push(c.movie(&pool, "Amber").await?);
    }
    ids.sort_unstable();
    let missing =
        catalog::create_item(&mut *pool.acquire().await?, c.library, Item::Movie, "A").await?;
    assert!(matches!(
        detail(&pool, c.admin, c.library, missing, "de").await,
        Err(AccountError::NotFound)
    ));
    let page = async |offset| title_page(&pool, c.admin, c.library, offset).await;
    assert!(matches!(page(-1).await, Err(AccountError::Invalid)));
    for (offset, expected) in [(0, &ids[..50]), (50, &ids[50..]), (51, &ids[51..])] {
        let result = page(offset).await?;
        assert_eq!(result.total, 51);
        assert_eq!(
            result.items.iter().map(|t| t.id).collect::<Vec<_>>(),
            expected
        );
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn edit_fields_use_only_the_requested_language_and_leave_the_actor_preference_intact(
    pool: PgPool,
) -> TestResult {
    let c = setup(&pool).await?;
    let item = c.movie(&pool, "Amber").await?;
    metadata::configure(&pool, c.admin, c.library, "fr", &["en"], &[Tvdb, Tmdb]).await?;
    metadata::set_language(&pool, c.admin, Some("en")).await?;
    let text = |field, value| Translation {
        field,
        language: "de-CH",
        value,
    };
    metadata::ingest(
        &pool,
        c.admin,
        item,
        Tmdb,
        &[
            text(Title, "Bernstein"),
            text(Overview, "Ein Film"),
            text(OriginalTitle, "Amber"),
            text(Tagline, "Gold"),
            Translation {
                language: "en",
                value: "English",
                field: Title,
            },
        ],
    )
    .await?;
    metadata::ingest(
        &pool,
        c.admin,
        item,
        Tvdb,
        &[text(Overview, "Ein anderer Film")],
    )
    .await?;
    metadata::correct(&pool, c.admin, item, text(Title, "Korrektur")).await?;
    let read = async |language: &str| detail(&pool, c.admin, c.library, item, language).await;
    assert!(matches!(read("de_CH").await, Err(AccountError::Invalid)));
    assert!(read("fr").await?.fields.is_empty());
    let form = read("DE-ch").await?;
    assert_eq!(form.title.name, "Amber");
    assert_eq!(form.language, "de-ch");
    assert_eq!(form.fields.len(), 4);
    for (field, value, source, locked) in [
        (Title, "Korrektur", "manual", true),
        (Overview, "Ein anderer Film", "tvdb", false),
        (OriginalTitle, "Amber", "tmdb", false),
        (Tagline, "Gold", "tmdb", false),
    ] {
        let entry = form.fields.iter().find(|f| f.field == field).unwrap();
        assert_eq!(entry.language, "de-ch");
        assert_eq!(entry.value, value);
        assert_eq!(entry.source, source);
        assert_eq!(entry.locked, locked);
        assert!(entry.updated_at.ends_with('Z'));
    }
    metadata::configure(&pool, c.admin, c.library, "fr", &["en"], &[Tvdb]).await?;
    let filtered = read("de-CH").await?;
    assert_eq!(filtered.fields.len(), 2);
    let preference: String =
        sqlx::query_scalar("SELECT language FROM metadata_preferences WHERE user_id=$1")
            .bind(c.admin)
            .fetch_one(&pool)
            .await?;
    assert_eq!(preference, "en");
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn image_summaries_follow_provider_order_and_the_current_manual_lock(
    pool: PgPool,
) -> TestResult {
    let c = setup(&pool).await?;
    let item = c.movie(&pool, "Amber").await?;
    // Only the image identity is read here. The payload is a PNG signature.
    sqlx::query(
        "INSERT INTO item_artwork(item_id, kind, source, asset, format, data)
         SELECT $1, kind, source, 'image', 'png', decode('89504e470d0a1a0a','hex')
         FROM (VALUES ('primary','tmdb'), ('primary','fanart'), ('backdrop','fanart')) AS art(kind, source)",
    ).bind(item).execute(&pool).await?;
    artwork::configure(&pool, c.admin, c.library, &[Fanart]).await?;
    let form = async || detail(&pool, c.admin, c.library, item, "en").await;
    let selected = form().await?;
    let poster = selected.primary.unwrap();
    assert_eq!(poster.source, "fanart");
    assert!(!poster.locked);
    let backdrop = selected.backdrop.unwrap();
    assert_ne!(poster.tag, backdrop.tag);
    assert_eq!(backdrop.source, "fanart");
    assert!(!backdrop.locked);
    artwork::lock(&pool, c.admin, item, Primary, poster.tag).await?;
    let pinned = form().await?;
    assert_eq!(
        pinned.primary,
        Some(Image {
            tag: poster.tag,
            source: "manual".into(),
            locked: true
        })
    );
    assert_eq!(pinned.backdrop, Some(backdrop));
    Ok(())
}
