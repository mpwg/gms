// SPDX-License-Identifier: AGPL-3.0-or-later

//! GMS #51. Synthetic translations exercise per-field language and provider
//! priority without contacting live metadata services.

use gms_store::{
    accounts, catalog,
    metadata::{
        self, Error,
        Field::{self, OriginalTitle, Overview, Tagline, Title},
        Provider::{Tmdb, Tvdb},
        Resolved, Translation,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

struct Catalog {
    admin: Uuid,
    viewer: Uuid,
    library: Uuid,
    movie: Uuid,
}

async fn setup(pool: &PgPool) -> sqlx::Result<Catalog> {
    let admin = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES('Robin','admin',true) RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    let viewer = accounts::create_pending_user(pool, admin, "Lee")
        .await
        .unwrap();
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES('Cinema','movies') RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    accounts::set_grant(pool, admin, viewer, library, true)
        .await
        .unwrap();
    let movie = catalog::create_item(
        &mut *pool.acquire().await?,
        library,
        catalog::Item::Movie,
        "Amber",
    )
    .await?;
    metadata::configure(pool, admin, library, "de", &["en"], &[Tmdb, Tvdb])
        .await
        .unwrap();
    Ok(Catalog {
        admin,
        viewer,
        library,
        movie,
    })
}

fn text<'a>(language: &'a str, field: Field, value: &'a str) -> Translation<'a> {
    Translation {
        language,
        field,
        value,
    }
}

fn check(rows: &[Resolved], field: Field, language: &str, source: &str, value: &str) {
    let resolved = row(rows, field);
    assert_eq!(resolved.language, language);
    assert_eq!(resolved.source, source);
    assert_eq!(resolved.value, value);
    assert_eq!(resolved.locked, source == "manual");
    assert!(resolved.updated_at.ends_with('Z'));
}

fn row(rows: &[Resolved], field: Field) -> &Resolved {
    rows.iter()
        .find(|r| r.field == field)
        .expect("missing metadata field")
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t1_prefer_french_for_each_field_before_falling_back_to_english(
    pool: PgPool,
) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    metadata::set_language(&pool, c.viewer, Some("FR"))
        .await
        .unwrap();
    metadata::ingest(
        &pool,
        c.admin,
        c.movie,
        Tmdb,
        &[
            text("fr", Title, "Ambre"),
            text("en", Overview, "A long voyage"),
        ],
    )
    .await
    .unwrap();
    metadata::ingest(
        &pool,
        c.admin,
        c.movie,
        Tvdb,
        &[
            text("fr", Title, "Le voyage"),
            text("fr", Overview, "Un long voyage"),
        ],
    )
    .await
    .unwrap();
    let rows = metadata::fields(&pool, c.viewer, c.movie).await.unwrap();
    assert_eq!(rows.len(), 2, "select both French fields independently");
    check(&rows, Title, "fr", "tmdb", "Ambre");
    check(&rows, Overview, "fr", "tvdb", "Un long voyage");
    metadata::configure(&pool, c.admin, c.library, "de", &["en"], &[Tvdb, Tmdb])
        .await
        .unwrap();
    let reordered = metadata::fields(&pool, c.viewer, c.movie).await.unwrap();
    check(&reordered, Title, "fr", "tvdb", "Le voyage");
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t2_default_language_replaces_only_the_missing_translation_on_later_import(
    pool: PgPool,
) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    let read = async |actor| metadata::fields(&pool, actor, c.movie).await.unwrap();
    let entries = [
        text("DE", Title, "Bernstein"),
        text("de", Tagline, "Ein Fund am Meer"),
        text("en", Overview, "A long voyage"),
        text("en", OriginalTitle, "Amber"),
    ];
    metadata::ingest(&pool, c.admin, c.movie, Tmdb, &entries)
        .await
        .unwrap();
    let first = read(c.viewer).await;
    assert_eq!(first.len(), 4);
    check(&first, Title, "de", "tmdb", "Bernstein");
    check(&first, Tagline, "de", "tmdb", "Ein Fund am Meer");
    check(&first, Overview, "en", "tmdb", "A long voyage");
    check(&first, OriginalTitle, "en", "tmdb", "Amber");
    metadata::ingest(&pool, c.admin, c.movie, Tmdb, &entries)
        .await
        .unwrap();
    assert_eq!(
        read(c.viewer).await,
        first,
        "identical imports must retain timestamps"
    );
    metadata::set_language(&pool, c.admin, Some("en"))
        .await
        .unwrap();
    metadata::ingest(
        &pool,
        c.admin,
        c.movie,
        Tvdb,
        &[text("de", Overview, "Eine lange Reise")],
    )
    .await
    .unwrap();
    let updated = read(c.viewer).await;
    check(&updated, Overview, "de", "tvdb", "Eine lange Reise");
    for field in [Title, Tagline, OriginalTitle] {
        assert_eq!(row(&updated, field), row(&first, field));
    }
    check(
        &read(c.admin).await,
        Overview,
        "en",
        "tmdb",
        "A long voyage",
    );
    metadata::set_language(&pool, c.admin, None).await.unwrap();
    assert_eq!(read(c.admin).await, updated);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t3_manual_lock_survives_import_and_unlock_reveals_the_newest_provider_value(
    pool: PgPool,
) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    let read = async || metadata::fields(&pool, c.viewer, c.movie).await.unwrap();
    let correction = text("DE", Title, "Handfassung");
    metadata::ingest(
        &pool,
        c.admin,
        c.movie,
        Tmdb,
        &[text("de", Title, "Erste Fassung")],
    )
    .await
    .unwrap();
    let old = read().await;
    metadata::correct(&pool, c.admin, c.movie, correction)
        .await
        .unwrap();
    metadata::correct(&pool, c.admin, c.movie, text("de", Tagline, "Handarbeit"))
        .await
        .unwrap();
    let locked = read().await;
    check(&locked, Title, "de", "manual", "Handfassung");
    metadata::correct(&pool, c.admin, c.movie, correction)
        .await
        .unwrap();
    metadata::ingest(
        &pool,
        c.admin,
        c.movie,
        Tmdb,
        &[
            text("de", Title, "Neue Fassung"),
            text("de", Overview, "Neu"),
            text("en", Title, "Updated title"),
        ],
    )
    .await
    .unwrap();
    metadata::unlock(&pool, c.admin, c.movie, "en", Title)
        .await
        .unwrap();
    let after = read().await;
    assert_eq!(row(&locked, Title), row(&after, Title));
    check(&after, Overview, "de", "tmdb", "Neu");
    metadata::set_language(&pool, c.viewer, Some("en"))
        .await
        .unwrap();
    check(&read().await, Title, "en", "tmdb", "Updated title");
    metadata::set_language(&pool, c.viewer, None).await.unwrap();
    metadata::unlock(&pool, c.admin, c.movie, "dE", Title)
        .await
        .unwrap();
    let released = read().await;
    check(&released, Title, "de", "tmdb", "Neue Fassung");
    assert_ne!(
        row(&released, Title).updated_at,
        row(&old, Title).updated_at
    );
    assert_eq!(row(&released, Tagline), row(&locked, Tagline));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn authorized_readers_can_set_only_their_own_preference(pool: PgPool) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    let entry = text("fr", Title, "Ambre");
    metadata::ingest(
        &pool,
        c.admin,
        c.movie,
        Tmdb,
        &[entry, text("de", Title, "Bernstein")],
    )
    .await
    .unwrap();
    metadata::set_language(&pool, c.viewer, Some("fr"))
        .await
        .unwrap();
    let read = async |actor| metadata::fields(&pool, actor, c.movie).await.unwrap();
    check(&read(c.viewer).await, Title, "fr", "tmdb", "Ambre");
    check(&read(c.admin).await, Title, "de", "tmdb", "Bernstein");
    let deny_writes = async |actor| {
        let denied = Err(Error::Forbidden);
        assert_eq!(
            metadata::configure(&pool, actor, c.library, "fr", &[], &[Tmdb]).await,
            denied
        );
        assert_eq!(
            metadata::ingest(&pool, actor, c.movie, Tvdb, &[entry]).await,
            denied
        );
        assert_eq!(
            metadata::correct(&pool, actor, c.movie, entry).await,
            denied
        );
        assert_eq!(
            metadata::unlock(&pool, actor, c.movie, "fr", Title).await,
            denied
        );
    };
    deny_writes(c.viewer).await;
    accounts::set_grant(&pool, c.admin, c.viewer, c.library, false)
        .await
        .unwrap();
    assert!(read(c.viewer).await.is_empty());
    accounts::set_grant(&pool, c.admin, c.viewer, c.library, true)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET enabled=false WHERE id=ANY($1)")
        .bind([c.admin, c.viewer])
        .execute(&pool)
        .await?;
    for actor in [c.admin, c.viewer, Uuid::new_v4()] {
        assert!(read(actor).await.is_empty());
        assert_eq!(
            metadata::set_language(&pool, actor, None).await,
            Err(Error::Forbidden)
        );
        assert_eq!(
            metadata::set_language(&pool, actor, Some("de")).await,
            Err(Error::Forbidden)
        );
        deny_writes(actor).await;
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_policies_and_language_tags_leave_prior_choices_intact(
    pool: PgPool,
) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    let policy = async |fallbacks: &[&str], providers: &[metadata::Provider]| {
        metadata::configure(&pool, c.admin, c.library, "DE-ch", fallbacks, providers).await
    };
    metadata::ingest(
        &pool,
        c.admin,
        c.movie,
        Tmdb,
        &[
            text("de-CH", Title, "Bernstein"),
            text("es-419", Overview, "El viaje"),
            text("sr-Latn-RS", Overview, "Putovanje"),
            text("eng", Title, "Amber"),
        ],
    )
    .await
    .unwrap();
    policy(&["es-419", "sr-Latn-RS"], &[Tmdb]).await.unwrap();
    let read = async || metadata::fields(&pool, c.viewer, c.movie).await.unwrap();
    let expected = read().await;
    check(&expected, Title, "de-ch", "tmdb", "Bernstein");
    check(&expected, Overview, "es-419", "tmdb", "El viaje");
    for fallbacks in [
        &["de-CH"][..],
        &["es-419", "ES-419"],
        &["en_US"],
        &[
            "aa", "ab", "ac", "ad", "ae", "af", "ag", "ah", "ai", "aj", "ak", "al", "am", "an",
            "ao", "ap", "aq",
        ],
    ] {
        assert_eq!(policy(fallbacks, &[Tmdb]).await, Err(Error::Invalid));
    }
    assert_eq!(policy(&[], &[]).await, Err(Error::Invalid));
    assert_eq!(policy(&[], &[Tvdb, Tvdb]).await, Err(Error::Invalid));
    assert_eq!(read().await, expected);
    metadata::set_language(&pool, c.viewer, Some("sr-LATN-rs"))
        .await
        .unwrap();
    check(&read().await, Overview, "sr-latn-rs", "tmdb", "Putovanje");
    metadata::set_language(&pool, c.viewer, Some("ENG"))
        .await
        .unwrap();
    for invalid in [
        "",
        "e",
        "engl",
        "de_",
        "de-12",
        "fr-1234",
        "en-US-Latn",
        "en-US-US",
        "de--CH",
        "de-CH-",
        "fr-LâtN",
        "en-us\0",
        "en US",
        " en",
        "fr-CA-u-nu-latn",
    ] {
        assert_eq!(
            metadata::set_language(&pool, c.viewer, Some(invalid)).await,
            Err(Error::Invalid),
            "{invalid:?}"
        );
    }
    check(&read().await, Title, "eng", "tmdb", "Amber");
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_batches_never_publish_their_valid_prefix(pool: PgPool) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    let ingest = async |items: &[Translation<'_>]| {
        metadata::ingest(&pool, c.admin, c.movie, Tmdb, items).await
    };
    let limit = "æ".repeat(32_768);
    let oversized = format!("{limit}x");
    ingest(&[text("de", Title, "Bernstein"), text("de", Overview, &limit)])
        .await
        .unwrap();
    let first = metadata::fields(&pool, c.viewer, c.movie).await.unwrap();
    assert_eq!(row(&first, Overview).value.len(), 65_536);
    for invalid in [
        text("de", Title, "Neu"),
        text("DE", Title, "Anders"),
        text("xx_x", Tagline, "Valid"),
        text("de", Overview, ""),
        text("de", Overview, " \n\t "),
        text("de", Overview, "a\0b"),
        text("de", Overview, &oversized),
    ] {
        assert_eq!(
            ingest(&[text("de", Title, "Neu"), invalid]).await,
            Err(Error::Invalid)
        );
    }
    assert_eq!(
        metadata::correct(&pool, c.admin, c.movie, text("de", Overview, "  ")).await,
        Err(Error::Invalid)
    );
    assert_eq!(
        metadata::unlock(&pool, c.admin, c.movie, "?", Title).await,
        Err(Error::Invalid)
    );
    assert!(
        metadata::fields(&pool, c.viewer, c.movie).await.unwrap() == first,
        "failed import changed the previous values"
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn empty_imports_and_unknown_targets_preserve_existing_translations(
    pool: PgPool,
) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    let entry = text("de", Title, "Bernstein");
    metadata::ingest(&pool, c.admin, c.movie, Tmdb, &[entry])
        .await
        .unwrap();
    let first = metadata::fields(&pool, c.viewer, c.movie).await.unwrap();
    check(&first, Title, "de", "tmdb", "Bernstein");
    metadata::ingest(&pool, c.admin, c.movie, Tmdb, &[])
        .await
        .unwrap();
    let absent = Uuid::new_v4();
    assert!(
        metadata::fields(&pool, c.admin, absent)
            .await
            .unwrap()
            .is_empty()
    );
    for result in [
        metadata::configure(&pool, c.admin, absent, "de", &[], &[Tmdb]).await,
        metadata::ingest(&pool, c.admin, absent, Tmdb, &[]).await,
        metadata::correct(&pool, c.admin, absent, entry).await,
        metadata::unlock(&pool, c.admin, absent, "de", Title).await,
    ] {
        assert_eq!(result, Err(Error::Invalid));
    }
    assert_eq!(
        metadata::fields(&pool, c.viewer, c.movie).await.unwrap(),
        first
    );
    Ok(())
}
