// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    browse::{Filter, detail, items, libraries},
    catalog::{Item, create_item, edition, link_file, register_root, save_file},
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

async fn user(db: &mut PgConnection, role: &str) -> sqlx::Result<Uuid> {
    sqlx::query_scalar("INSERT INTO users(username,role,enabled) VALUES ($1,$1,true) RETURNING id")
        .bind(role)
        .fetch_one(db)
        .await
}

async fn library(db: &mut PgConnection, kind: &str, grant: Option<Uuid>) -> sqlx::Result<Uuid> {
    let id = sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ($1,$1) RETURNING id")
        .bind(kind)
        .fetch_one(&mut *db)
        .await?;
    if let Some(actor) = grant {
        sqlx::query("INSERT INTO library_grants(user_id,library_id) VALUES ($1,$2)")
            .bind(actor)
            .bind(id)
            .execute(db)
            .await?;
    }
    Ok(id)
}

async fn attach(
    db: &mut PgConnection,
    library: Uuid,
    item: Uuid,
    number: u128,
) -> sqlx::Result<()> {
    let root = register_root(db, library, &format!("/media/{library}")).await?;
    let file = Uuid::from_u128(number);
    let cut = edition(db, item, "Standard").await?;
    save_file(db, library, root, file, &format!("{number}.mkv")).await?;
    link_file(db, cut, file).await
}

async fn show(db: &mut PgConnection, shows: Uuid, file: u128) -> sqlx::Result<(Uuid, Uuid, Uuid)> {
    let series_id = create_item(db, shows, Item::Series, "Island").await?;
    let season_id = create_item(
        db,
        shows,
        Item::Season {
            series_id,
            number: 2,
        },
        "Fall",
    )
    .await?;
    let episode = create_item(
        db,
        shows,
        Item::Episode {
            season_id,
            number: 3,
        },
        "Sunset",
    )
    .await?;
    attach(db, shows, episode, file).await?;
    Ok((series_id, season_id, episode))
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn search_counts_only_readable_films_before_paging(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let actor = user(&mut db, "user").await?;
    let visible = library(&mut db, "movies", Some(actor)).await?;
    let hidden = library(&mut db, "movies", None).await?;
    let first = create_item(&mut db, hidden, Item::Movie, "A River").await?;
    let second = create_item(&mut db, visible, Item::Movie, "The River").await?;
    attach(&mut db, hidden, first, 1).await?;
    attach(&mut db, visible, second, 2).await?;
    attach(&mut db, visible, second, 3).await?;
    drop(db);

    let filter = Filter {
        search_term: Some("iVe"),
        limit: Some(1),
        ..Default::default()
    };
    let page = items(&pool, actor, &filter).await?;
    assert_eq!(page.total, 1);
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id, second);
    assert!(detail(&pool, actor, first).await?.is_none());

    let next = items(
        &pool,
        actor,
        &Filter {
            start_index: 1,
            ..filter
        },
    )
    .await?;
    assert!(next.items.is_empty());
    assert_eq!(next.total, 1);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn episode_one_is_scoped_to_its_season_and_series(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let actor = user(&mut db, "user").await?;
    let shows = library(&mut db, "shows", Some(actor)).await?;
    let series_id = create_item(&mut db, shows, Item::Series, "Harbor").await?;
    show(&mut db, shows, 3).await?;
    let mut expected = Vec::new();
    for (number, name, file) in [(1, "Winter", 1), (2, "Autumn", 2)] {
        let season_id =
            create_item(&mut db, shows, Item::Season { series_id, number }, name).await?;
        let episode = create_item(
            &mut db,
            shows,
            Item::Episode {
                season_id,
                number: 1,
            },
            "Home",
        )
        .await?;
        attach(&mut db, shows, episode, file).await?;
        expected.push((season_id, episode, number, name));
    }
    drop(db);

    let episodes = Filter {
        series_id: Some(series_id),
        kinds: &["episode"],
        ..Default::default()
    };
    let page = items(&pool, actor, &episodes).await?;
    assert_eq!(page.total, 2);
    assert_eq!(page.items.len(), 2);
    for ((season_id, episode, number, name), entry) in expected.into_iter().zip(page.items) {
        assert_eq!(entry.id, episode);
        assert_eq!(entry.series_id, Some(series_id));
        assert_eq!(entry.series_name.as_deref(), Some("Harbor"));
        assert_eq!(entry.parent_id, Some(season_id));
        assert_eq!(entry.season_id, Some(season_id));
        assert_eq!(entry.season_name.as_deref(), Some(name));
        assert_eq!(entry.parent_index_number, Some(number));
        assert_eq!(entry.index_number, Some(1));

        let filter = Filter {
            season_id: Some(season_id),
            ..episodes
        };
        let page = items(&pool, actor, &filter).await?;
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].id, episode);

        let by_number = Filter {
            season: Some(number),
            ..episodes
        };
        let page = items(&pool, actor, &by_number).await?;
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].id, episode);
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn detail_and_libraries_follow_current_access(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let actor = user(&mut db, "user").await?;
    let admin = user(&mut db, "admin").await?;
    let movies = library(&mut db, "movies", None).await?;
    let movie = create_item(&mut db, movies, Item::Movie, "River").await?;
    attach(&mut db, movies, movie, 1).await?;
    drop(db);

    assert_eq!(detail(&pool, admin, movie).await?.unwrap().id, movie);
    assert_eq!(libraries(&pool, admin).await?[0].id, movies);
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(admin)
        .execute(&pool)
        .await?;
    for denied in [actor, admin, Uuid::nil()] {
        assert!(detail(&pool, denied, movie).await?.is_none());
        assert!(libraries(&pool, denied).await?.is_empty());
        assert_eq!(items(&pool, denied, &Filter::default()).await?.total, 0);
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn search_matches_literal_case_insensitive_substrings(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let actor = user(&mut db, "user").await?;
    let movies = library(&mut db, "movies", Some(actor)).await?;
    let target = create_item(&mut db, movies, Item::Movie, r"Das Große_100%\Film").await?;
    let other = create_item(&mut db, movies, Item::Movie, "Das grosseX100XFilm").await?;
    attach(&mut db, movies, target, 1).await?;
    attach(&mut db, movies, other, 2).await?;
    drop(db);

    for term in ["GROSSE_", "%", r"\", "_100"] {
        let filter = Filter {
            search_term: Some(term),
            ..Default::default()
        };
        let page = items(&pool, actor, &filter).await?;
        assert_eq!(page.total, 1, "{term:?}");
        assert_eq!(page.items[0].id, target, "{term:?}");
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn parents_select_direct_children_or_descendants(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let actor = user(&mut db, "user").await?;
    let shows = library(&mut db, "shows", Some(actor)).await?;
    let (series_id, season_id, episode) = show(&mut db, shows, 1).await?;
    let movies = library(&mut db, "movies", Some(actor)).await?;
    let movie = create_item(&mut db, movies, Item::Movie, "Island").await?;
    attach(&mut db, movies, movie, 2).await?;
    drop(db);

    for (parent, child, descendants) in [
        (shows, series_id, 3),
        (series_id, season_id, 2),
        (season_id, episode, 1),
        (movies, movie, 1),
    ] {
        let filter = Filter {
            parent_id: Some(parent),
            ..Default::default()
        };
        let page = items(&pool, actor, &filter).await?;
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].id, child);
        let tree = items(
            &pool,
            actor,
            &Filter {
                recursive: true,
                ..filter
            },
        )
        .await?;
        assert_eq!(tree.total, descendants);
    }
    let season = detail(&pool, actor, season_id).await?.unwrap();
    assert_eq!(season.series_id, Some(series_id));
    assert_eq!(season.index_number, Some(2));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn requested_ids_still_require_read_access_and_only_count_once(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let actor = user(&mut db, "user").await?;
    let shows = library(&mut db, "shows", Some(actor)).await?;
    let (_, _, episode) = show(&mut db, shows, 1).await?;
    let other = library(&mut db, "shows", None).await?;
    let (_, _, hidden) = show(&mut db, other, 2).await?;
    drop(db);

    let filter = Filter {
        ids: &[episode, hidden, episode],
        ..Default::default()
    };
    let page = items(&pool, actor, &filter).await?;
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].id, episode);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn losing_the_last_file_hides_the_episode_and_empty_ancestors(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let actor = user(&mut db, "user").await?;
    let shows = library(&mut db, "shows", Some(actor)).await?;
    let (series_id, season_id, episode) = show(&mut db, shows, 1).await?;
    attach(&mut db, shows, episode, 2).await?;
    drop(db);

    for (file, remaining) in [(1, 3), (2, 0)] {
        sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
            .bind(Uuid::from_u128(file))
            .execute(&pool)
            .await?;
        let page = items(&pool, actor, &Filter::default()).await?;
        assert_eq!(page.total, remaining);
    }
    for id in [series_id, season_id, episode] {
        assert!(detail(&pool, actor, id).await?.is_none());
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn localized_hierarchy_is_scoped_to_viewer_and_library_and_keeps_numbering(
    pool: PgPool,
) -> sqlx::Result<()> {
    use gms_store::metadata::{self, Field, Provider, Translation};
    let mut db = pool.acquire().await?;
    let admin = user(&mut db, "admin").await?;
    let viewer = user(&mut db, "user").await?;
    let shows = library(&mut db, "shows", Some(viewer)).await?;
    let (series, season, episode) = show(&mut db, shows, 1).await?;
    let hidden = library(&mut db, "shows", None).await?;
    let (_, _, secret) = show(&mut db, hidden, 2).await?;
    drop(db);
    metadata::configure(
        &pool,
        admin,
        shows,
        "en",
        &["fr"],
        &[Provider::Tmdb, Provider::Tvdb],
    )
    .await
    .unwrap();
    metadata::set_language(&pool, viewer, Some("de"))
        .await
        .unwrap();
    for (id, language, value) in [
        (series, "de", "Insel"),
        (season, "fr", "Automne"),
        (episode, "de", "Abend"),
        (episode, "en", "Dusk"),
        (secret, "de", "Abend"),
    ] {
        metadata::ingest(
            &pool,
            admin,
            id,
            Provider::Tmdb,
            &[Translation {
                language,
                field: Field::Title,
                value,
            }],
        )
        .await
        .unwrap();
    }
    let first = detail(&pool, viewer, episode).await?.unwrap();
    assert_eq!(first.name, "Abend");
    assert_eq!(first.series_name.as_deref(), Some("Insel"));
    assert_eq!(first.season_name.as_deref(), Some("Automne"));
    assert_eq!(first.parent_index_number, Some(2));
    assert_eq!(first.index_number, Some(3));
    let second = detail(&pool, admin, episode).await?.unwrap();
    assert_eq!(second.id, first.id);
    assert_eq!(second.name, "Dusk");
    assert_eq!(second.series_name.as_deref(), Some("Island"));
    assert_eq!(second.season_name.as_deref(), Some("Automne"));
    let page = items(
        &pool,
        viewer,
        &Filter {
            search_term: Some("abend"),
            ..Filter::default()
        },
    )
    .await?;
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].id, episode);
    assert!(detail(&pool, viewer, secret).await?.is_none());
    let raw: String = sqlx::query_scalar("SELECT name FROM items WHERE id=$1")
        .bind(episode)
        .fetch_one(&pool)
        .await?;
    assert_eq!(raw, "Sunset");
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn changing_language_also_reorders_favorites_without_rewriting_them(
    pool: PgPool,
) -> sqlx::Result<()> {
    use gms_store::{
        metadata::{self, Field, Provider, Translation},
        user_data::{self, Update},
    };
    let mut db = pool.acquire().await?;
    let admin = user(&mut db, "admin").await?;
    let movies = library(&mut db, "movies", None).await?;
    let first = create_item(&mut db, movies, Item::Movie, "Zulu").await?;
    let second = create_item(&mut db, movies, Item::Movie, "Mitte").await?;
    attach(&mut db, movies, first, 1).await?;
    attach(&mut db, movies, second, 2).await?;
    drop(db);
    metadata::configure(&pool, admin, movies, "de", &[], &[Provider::Tmdb])
        .await
        .unwrap();
    for id in [first, second] {
        user_data::update(
            &pool,
            admin,
            id,
            Update {
                is_favorite: Some(true),
                ..Update::default()
            },
        )
        .await?
        .unwrap();
    }
    metadata::ingest(
        &pool,
        admin,
        first,
        Provider::Tmdb,
        &[Translation {
            language: "en",
            field: Field::Title,
            value: "Alpha",
        }],
    )
    .await
    .unwrap();
    assert_eq!(user_data::favorites(&pool, admin).await?, [second, first]);
    metadata::set_language(&pool, admin, Some("en"))
        .await
        .unwrap();
    assert_eq!(user_data::favorites(&pool, admin).await?, [first, second]);
    metadata::set_language(&pool, admin, None).await.unwrap();
    assert_eq!(user_data::favorites(&pool, admin).await?, [second, first]);
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrading_preserves_the_local_poster_and_only_the_backdrop_gets_a_new_tag(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    use gms_store::artwork::{self, Kind, Provider};
    let migrations = sqlx::migrate!();
    migrations.run_to(27, &pool).await?;
    let mut db = pool.acquire().await?;
    let actor = user(&mut db, "admin").await?;
    let movies = library(&mut db, "movies", None).await?;
    let movie = create_item(&mut db, movies, Item::Movie, "Echo").await?;
    attach(&mut db, movies, movie, 7).await?;
    // Minimal old-schema bytes. A migration must not decode or re-encode them.
    let bytes = b"\x89PNG\r\n\x1a\nlegacy";
    let tag: Uuid = sqlx::query_scalar(
        "INSERT INTO item_posters(item_id,format,data) VALUES($1,'png',$2) RETURNING tag",
    )
    .bind(movie)
    .bind(bytes.as_slice())
    .fetch_one(&mut *db)
    .await?;
    drop(db);
    migrations.run_to(28, &pool).await?;
    let after = artwork::get(&pool, actor, movie, Kind::Primary, true)
        .await?
        .expect("local poster");
    assert_eq!(after.data.as_deref(), Some(bytes.as_slice()));
    assert_eq!(after.source, "manual");
    assert_eq!(after.tag, tag);
    let alternative = sqlx::query_scalar::<_, Uuid>(
        "INSERT INTO item_artwork(item_id,kind,source,asset,format,data)
         VALUES($1,'backdrop','fanart','sky','png',$2) RETURNING tag",
    )
    .bind(movie)
    .bind(bytes.as_slice())
    .fetch_one(&pool)
    .await?;
    artwork::configure(&pool, actor, movies, &[Provider::Fanart]).await?;
    let current = detail(&pool, actor, movie).await?.unwrap();
    assert_eq!(current.primary_tag, Some(tag));
    assert_eq!(current.backdrop_tag, Some(alternative));
    let visible = artwork::get(&pool, actor, movie, Kind::Backdrop, false)
        .await?
        .unwrap();
    assert_eq!(visible.tag, alternative);
    assert_ne!(visible.tag, tag);
    assert!(visible.data.is_none());
    Ok(())
}
