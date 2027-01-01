// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{self, AccountError},
    artwork::{self, Provider as Art},
    catalog,
    library_settings::{Root, load},
    metadata::{self, Provider as Text},
};
use sqlx::PgPool;
use uuid::Uuid;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn setup(pool: &PgPool) -> Result<(Uuid, Uuid)> {
    let operator = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ('Robin','admin',true) RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    Ok((operator, library))
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn library_defaults_and_independent_provider_orders_survive_round_trips(
    pool: PgPool,
) -> Result {
    let (operator, library) = setup(&pool).await?;
    sqlx::query("UPDATE server_identity SET metadata_language='de-CH'")
        .execute(&pool)
        .await?;
    metadata::set_language(&pool, operator, Some("es")).await?;
    let initial = load(&pool, operator, library).await?;
    assert_eq!(initial.library.id, library);
    assert_eq!(initial.library.name, "Cinema");
    assert_eq!(initial.library.kind, "movies");
    assert!(initial.roots.is_empty());
    assert_eq!(initial.default_language, "de-ch");
    assert!(initial.fallbacks.is_empty());
    assert_eq!(initial.text_providers, [Text::Tmdb, Text::Tvdb]);
    assert_eq!(
        initial.artwork_providers,
        [Art::Tmdb, Art::Tvdb, Art::Fanart]
    );
    let written: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM metadata_policies) OR EXISTS(SELECT FROM artwork_policies)",
    )
    .fetch_one(&pool)
    .await?;
    assert!(!written);

    artwork::configure(&pool, operator, library, &[Art::Fanart, Art::Tmdb]).await?;
    let images = load(&pool, operator, library).await?;
    assert_eq!(images.artwork_providers, [Art::Fanart, Art::Tmdb]);
    assert_eq!(images.text_providers, [Text::Tmdb, Text::Tvdb]);
    assert_eq!(images.default_language, "de-ch");

    metadata::configure(
        &pool,
        operator,
        library,
        "fr-CA",
        &["de-CH", "en"],
        &[Text::Tvdb, Text::Tmdb],
    )
    .await?;
    let both = load(&pool, operator, library).await?;
    assert_eq!(both.default_language, "fr-ca");
    assert_eq!(both.fallbacks, ["de-ch", "en"]);
    assert_eq!(both.text_providers, [Text::Tvdb, Text::Tmdb]);
    assert_eq!(both.artwork_providers, [Art::Fanart, Art::Tmdb]);

    artwork::configure(&pool, operator, library, &[Art::Tvdb]).await?;
    let changed = load(&pool, operator, library).await?;
    assert_eq!(changed.artwork_providers, [Art::Tvdb]);
    assert_eq!(changed.default_language, "fr-ca");
    assert_eq!(changed.fallbacks, ["de-ch", "en"]);
    assert_eq!(changed.text_providers, [Text::Tvdb, Text::Tmdb]);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn roots_are_scoped_ordered_and_include_the_last_committed_generation(
    pool: PgPool,
) -> Result {
    let (operator, library) = setup(&pool).await?;
    let other = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Series','shows') RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    let mut roots = pool.begin().await?;
    let second = catalog::register_root(&mut roots, library, "/media/second").await?;
    catalog::register_root(&mut roots, other, "/media/series").await?;
    let first = catalog::register_root(&mut roots, library, "/media/first").await?;
    sqlx::query("UPDATE media_roots SET scan_generation=4 WHERE id=$1")
        .bind(second)
        .execute(&mut *roots)
        .await?;
    roots.commit().await?;
    let mut pending = pool.begin().await?;
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(operator)
        .fetch_one(&mut *pending)
        .await?;
    sqlx::query("UPDATE media_roots SET scan_generation=5 WHERE id=$1")
        .bind(second)
        .execute(&mut *pending)
        .await?;
    let settings = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        load(&pool, operator, library),
    )
    .await
    .expect("reading settings blocked on an ongoing scan")?;
    assert_eq!(
        settings.roots,
        [
            Root {
                id: first,
                path: "/media/first".into(),
                scan_generation: 0
            },
            Root {
                id: second,
                path: "/media/second".into(),
                scan_generation: 4
            },
        ]
    );
    pending.commit().await?;
    assert_eq!(
        load(&pool, operator, library).await?.roots[1].scan_generation,
        5
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_enabled_admins_can_read_settings_or_learn_of_missing_libraries(
    pool: PgPool,
) -> Result {
    let (operator, library) = setup(&pool).await?;
    let viewer =
        sqlx::query_scalar("INSERT INTO users(username, enabled) VALUES ('Lee',true) RETURNING id")
            .fetch_one(&pool)
            .await?;
    accounts::set_grant(&pool, operator, viewer, library, true).await?;
    let missing = Uuid::new_v4();
    assert!(matches!(
        load(&pool, operator, missing).await,
        Err(AccountError::NotFound)
    ));
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(operator)
        .execute(&pool)
        .await?;
    for actor in [viewer, operator, Uuid::new_v4()] {
        for id in [library, missing] {
            assert!(matches!(
                load(&pool, actor, id).await,
                Err(AccountError::Forbidden)
            ));
        }
    }
    Ok(())
}
