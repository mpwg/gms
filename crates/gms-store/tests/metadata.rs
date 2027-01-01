// SPDX-License-Identifier: AGPL-3.0-or-later

//! GMS #51. Synthetic translations exercise per-field language and provider
//! priority without contacting live metadata services.

use gms_store::{
    accounts, catalog, managed,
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

async fn movie_id(pool: &PgPool, movie: Uuid, source: &str, value: &str) -> sqlx::Result<()> {
    catalog::save_external_id(
        &mut *pool.acquire().await?,
        movie,
        catalog::ExternalId {
            source,
            instance: "local",
            kind: catalog::ItemKind::Movie,
            value,
        },
    )
    .await?;
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn target_requires_admin_and_one_canonical_positive_id_on_this_item(
    pool: PgPool,
) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    let lookup = async |actor| metadata::target(&pool, actor, c.movie, Tmdb).await;
    let other = catalog::create_item(
        &mut *pool.acquire().await?,
        c.library,
        catalog::Item::Movie,
        "Amber",
    )
    .await?;
    movie_id(&pool, other, "tmdb", "42").await?;
    movie_id(&pool, c.movie, "tvdb", "42").await?;
    assert_eq!(lookup(c.admin).await, Err(Error::Invalid));
    movie_id(&pool, c.movie, "TMDb", "41").await?;
    let target = metadata::Target {
        id: 41,
        kind: catalog::ItemKind::Movie,
    };
    assert_eq!(lookup(c.admin).await, Ok(target));
    assert_eq!(lookup(c.viewer).await, Err(Error::Forbidden));
    for bad in [
        "0",
        "-1",
        "+41",
        "041",
        " 41",
        "41 ",
        "2147483648",
        "invalid",
    ] {
        sqlx::query("UPDATE external_ids SET external_id=$2 WHERE item_id=$1 AND source='TMDb'")
            .bind(c.movie)
            .bind(bad)
            .execute(&pool)
            .await?;
        assert_eq!(lookup(c.admin).await, Err(Error::Invalid), "{bad}");
    }
    sqlx::query("UPDATE external_ids SET external_id='41' WHERE item_id=$1 AND source='TMDb'")
        .bind(c.movie)
        .execute(&pool)
        .await?;
    movie_id(&pool, c.movie, "tmdb", "41").await?;
    assert_eq!(lookup(c.admin).await, Ok(target));
    movie_id(&pool, c.movie, "Tmdb", "43").await?;
    assert_eq!(lookup(c.admin).await, Err(Error::Invalid));
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(c.admin)
        .execute(&pool)
        .await?;
    assert_eq!(lookup(c.admin).await, Err(Error::Forbidden));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn identified_import_requires_a_single_current_provider_id_on_the_target(
    pool: PgPool,
) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    let import = async |actor, id, value: &str| {
        metadata::ingest_identified(&pool, actor, c.movie, Tmdb, id, &[text("de", Title, value)])
            .await
    };
    let other = catalog::create_item(
        &mut *pool.acquire().await?,
        c.library,
        catalog::Item::Movie,
        "Amber",
    )
    .await?;
    movie_id(&pool, other, "tmdb", "42").await?;
    movie_id(&pool, c.movie, "TVDB", "42").await?;
    assert_eq!(
        import(c.admin, 42, "Wrong title").await,
        Err(Error::Invalid)
    );
    movie_id(&pool, c.movie, "TmDb", "42").await?;
    assert_eq!(
        import(c.viewer, 42, "Not authorized").await,
        Err(Error::Forbidden)
    );
    import(c.admin, 42, "Confirmed").await.unwrap();
    assert_eq!(import(c.admin, 43, "Wrong ID").await, Err(Error::Invalid));
    movie_id(&pool, c.movie, "tmdb", "43").await?;
    for id in [42, 43] {
        assert_eq!(import(c.admin, id, "Ambiguous").await, Err(Error::Invalid));
    }
    let rows = metadata::fields(&pool, c.viewer, c.movie).await.unwrap();
    check(&rows, Title, "de", "tmdb", "Confirmed");
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn identified_import_uses_radarr_tmdb_and_sonarr_tvdb_ids_not_manager_numbers(
    pool: PgPool,
) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    let radarr = managed::register(&pool, c.admin, c.library, managed::Service::Radarr)
        .await
        .unwrap();
    let movies = br#"[{"id":7,"title":"Sky","path":"/movies/Sky","tmdbId":123,"hasFile":false}]"#;
    managed::radarr(&pool, c.admin, radarr, movies, b"[]")
        .await
        .unwrap();
    let shows =
        sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES('Shows','shows') RETURNING id")
            .fetch_one(&pool)
            .await?;
    let sonarr = managed::register(&pool, c.admin, shows, managed::Service::Sonarr)
        .await
        .unwrap();
    let series = br#"[{"id":7,"title":"Wave","path":"/shows/Wave","tvdbId":456}]"#;
    let episodes = br#"[{"id":8,"seriesId":7,"seasonNumber":1,"episodeNumber":1,"title":"Pilot","hasFile":false}]"#;
    managed::sonarr(&pool, c.admin, sonarr, series, episodes, b"[]")
        .await
        .unwrap();
    let item = async |kind: &str| {
        sqlx::query_scalar("SELECT item_id FROM external_ids WHERE kind=$1")
            .bind(kind)
            .fetch_one(&pool)
            .await
    };
    let movie = item("movie").await?;
    let show = item("series").await?;
    let episode = item("episode").await?;
    for (item, provider, id, kind) in [
        (movie, Tmdb, 123, catalog::ItemKind::Movie),
        (show, Tvdb, 456, catalog::ItemKind::Series),
    ] {
        assert_eq!(
            metadata::target(&pool, c.admin, item, provider).await,
            Ok(metadata::Target { id, kind })
        );
    }
    let import = async |item, provider, id| {
        metadata::ingest_identified(
            &pool,
            c.admin,
            item,
            provider,
            id,
            &[text("en", Title, "A day")],
        )
        .await
    };
    for (target, provider, id) in [
        (movie, Tmdb, 7),
        (movie, Tvdb, 123),
        (show, Tvdb, 7),
        (show, Tmdb, 456),
        (episode, Tvdb, 8),
        (episode, Tvdb, 456),
    ] {
        assert_eq!(import(target, provider, id).await, Err(Error::Invalid));
    }
    import(movie, Tmdb, 123).await.unwrap();
    import(show, Tvdb, 456).await.unwrap();
    assert_eq!(
        metadata::target(&pool, c.admin, episode, Tvdb).await,
        Err(Error::Invalid)
    );
    // Sonarr v3 exposes a separate TVDB ID on each episode. Only that ID
    // can confirm this import, even when the episode already has a series.
    let updated = br#"[{"id":8,"seriesId":7,"seasonNumber":1,"episodeNumber":1,"title":"Pilot","tvdbId":789,"hasFile":false}]"#;
    managed::sonarr(&pool, c.admin, sonarr, series, updated, b"[]")
        .await
        .unwrap();
    assert_eq!(
        metadata::target(&pool, c.admin, episode, Tvdb).await,
        Ok(metadata::Target {
            id: 789,
            kind: catalog::ItemKind::Episode
        })
    );
    import(episode, Tvdb, 789).await.unwrap();
    movie_id(&pool, movie, "TMDB", "123").await?;
    import(movie, Tmdb, 123).await.unwrap();
    let changed = br#"[{"id":7,"title":"Sky","path":"/movies/Sky","tmdbId":124,"hasFile":false}]"#;
    managed::radarr(&pool, c.admin, radarr, changed, b"[]")
        .await
        .unwrap();
    for id in [123, 124] {
        assert_eq!(import(movie, Tmdb, id).await, Err(Error::Invalid));
    }
    assert_eq!(
        metadata::target(&pool, c.admin, movie, Tmdb).await,
        Err(Error::Invalid)
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn identified_import_waits_for_a_pending_provider_id_correction(
    pool: PgPool,
) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    movie_id(&pool, c.movie, "tmdb", "42").await?;
    let mut correction = pool.begin().await?;
    sqlx::query("UPDATE external_ids SET external_id='43' WHERE item_id=$1")
        .bind(c.movie)
        .execute(&mut *correction)
        .await?;
    let waiting = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM pg_locks
             WHERE NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",
        )
        .fetch_one(&mut *correction)
        .await
        .unwrap()
        {
            tokio::task::yield_now().await;
        }
    };
    let entries = [text("de", Title, "Obsolete")];
    let mut attempt = std::pin::pin!(metadata::ingest_identified(
        &pool, c.admin, c.movie, Tmdb, 42, &entries,
    ));
    tokio::select! {
        _ = &mut attempt => panic!("import did not wait for the pending ID correction"),
        () = waiting => (),
        () = tokio::time::sleep(std::time::Duration::from_secs(8)) => panic!("import never reached the ID lock"),
    }
    correction.commit().await?;
    assert_eq!(attempt.await, Err(Error::Invalid));
    assert!(
        metadata::fields(&pool, c.viewer, c.movie)
            .await
            .unwrap()
            .is_empty()
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn conflicting_regions_retire_only_the_affected_tmdb_fallback(
    pool: PgPool,
) -> sqlx::Result<()> {
    let c = setup(&pool).await?;
    movie_id(&pool, c.movie, "tmdb", "42").await?;
    movie_id(&pool, c.movie, "tvdb", "43").await?;
    let read = async || metadata::fields(&pool, c.viewer, c.movie).await.unwrap();
    let import = async |provider, id, rows: &[Translation<'_>]| {
        metadata::ingest_identified(&pool, c.admin, c.movie, provider, id, rows).await
    };
    import(
        Tmdb,
        42,
        &[
            text("de", Title, "Bernstein"),
            text("de-CH", Title, "Bernstein"),
            text("de", Overview, "Eine Reise"),
            text("de-CH", Overview, "Eine Reise"),
            text("en", Title, "Amber"),
            text("en-US", Title, "Amber"),
        ],
    )
    .await
    .unwrap();
    import(Tvdb, 43, &[text("de", Title, "Das Meer")])
        .await
        .unwrap();
    let first = read().await;
    check(&first, Title, "de", "tmdb", "Bernstein");

    let variants = [
        text("DE-CH", Title, "Am See"),
        text("de-DE", Title, "An der See"),
    ];
    assert_eq!(import(Tmdb, 7, &variants).await, Err(Error::Invalid));
    import(Tmdb, 42, &[]).await.unwrap();
    assert_eq!(read().await, first);
    metadata::correct(&pool, c.admin, c.movie, text("de", Title, "Handfassung"))
        .await
        .unwrap();
    let manual = read().await;
    import(Tmdb, 42, &variants).await.unwrap();
    assert_eq!(read().await, manual);
    metadata::unlock(&pool, c.admin, c.movie, "de", Title)
        .await
        .unwrap();

    let resolved = read().await;
    check(&resolved, Title, "de", "tvdb", "Das Meer");
    assert_eq!(row(&resolved, Overview), row(&first, Overview));
    for (tag, value) in [
        ("de-ch", "Am See"),
        ("de-de", "An der See"),
        ("en", "Amber"),
    ] {
        metadata::set_language(&pool, c.viewer, Some(tag))
            .await
            .unwrap();
        check(&read().await, Title, tag, "tmdb", value);
    }

    // TVDB responses are partial, so the existing language-wide value
    // remains applicable even when different regions have specific texts.
    import(Tvdb, 43, &variants).await.unwrap();
    metadata::set_language(&pool, c.viewer, None).await.unwrap();
    assert_eq!(read().await, resolved);
    Ok(())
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
