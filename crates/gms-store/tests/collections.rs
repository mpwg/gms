// SPDX-License-Identifier: AGPL-3.0-or-later

//! #89 T3. Jellyfin 12.4.0 kept A,B after adding B twice, then reported
//! only B after removing A. GMS rechecks library access for every read.

use gms_store::{
    browse,
    catalog::{self, Item},
    collections::{Change, Collection, Error, change, create, for_item, members},
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

struct Fixture {
    admin: Uuid,
    viewer: Uuid,
    a: Uuid,
    b: Uuid,
}

async fn attach(db: &mut PgConnection, library: Uuid, item: Uuid) -> sqlx::Result<()> {
    let root = catalog::register_root(db, library, &format!("/library/{library}")).await?;
    let file = Uuid::new_v4();
    catalog::save_file(db, library, root, file, &format!("{file}.mkv")).await?;
    let cut = catalog::edition(db, item, "Standard").await?;
    catalog::link_file(db, cut, file).await
}

async fn setup(pool: &PgPool) -> sqlx::Result<Fixture> {
    let mut db = pool.acquire().await?;
    let admin = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES('Robin','admin',true) RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    let viewer = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES('Sam','user',true) RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    let mut movie = async |name: &str, visible: bool| -> sqlx::Result<Uuid> {
        let library =
            sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES($1,'movies') RETURNING id")
                .bind(name)
                .fetch_one(&mut *db)
                .await?;
        if visible {
            sqlx::query("INSERT INTO library_grants(user_id,library_id) VALUES($1,$2)")
                .bind(viewer)
                .bind(library)
                .execute(&mut *db)
                .await?;
        }
        let item = catalog::create_item(&mut db, library, Item::Movie, name).await?;
        attach(&mut db, library, item).await?;
        Ok(item)
    };
    let a = movie("Amber", true).await?;
    let b = movie("Blue", false).await?;
    Ok(Fixture {
        admin,
        viewer,
        a,
        b,
    })
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn duplicate_additions_keep_order_and_removal_preserves_the_movie(
    pool: PgPool,
) -> Result<(), Error> {
    let Fixture { admin, a, b, .. } = setup(&pool).await?;
    let id = create(&pool, admin, " Double bill ", &[a], true).await?;
    for _ in 0..2 {
        change(&pool, admin, id, &[b], Change::Add).await?;
    }
    assert_eq!(members(&pool, admin, id).await?, Some(vec![a, b]));
    change(&pool, admin, id, &[a], Change::Remove).await?;
    assert_eq!(members(&pool, admin, id).await?, Some(vec![b]));
    assert!(browse::detail(&pool, admin, a).await?.is_some());
    let page = for_item(&pool, admin, a, 0, None).await?;
    assert!(page.items.is_empty());
    assert_eq!(page.total, 0);
    let page = for_item(&pool, admin, b, 0, None).await?;
    assert_eq!(
        page.items,
        [Collection {
            id,
            name: "Double bill".into(),
            locked: true
        }]
    );
    assert_eq!(page.total, 1);
    change(&pool, admin, id, &[b, a, a], Change::Add).await?;
    assert_eq!(members(&pool, admin, id).await?, Some(vec![b, a]));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn an_item_outside_the_grant_cannot_reveal_a_collection(pool: PgPool) -> Result<(), Error> {
    let Fixture {
        admin,
        viewer,
        a,
        b,
    } = setup(&pool).await?;
    let id = create(&pool, admin, "Pair", &[b, a, b], false).await?;
    assert_eq!(members(&pool, viewer, id).await?, Some(vec![a]));
    assert_eq!(for_item(&pool, viewer, a, 0, None).await?.items[0].id, id);
    assert!(matches!(
        for_item(&pool, viewer, b, 0, None).await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        for_item(&pool, admin, Uuid::nil(), 0, None).await,
        Err(Error::Missing)
    ));
    assert_eq!(members(&pool, viewer, a).await?, None);
    sqlx::query("DELETE FROM library_grants WHERE user_id=$1")
        .bind(viewer)
        .execute(&pool)
        .await?;
    assert_eq!(members(&pool, viewer, id).await?, None);
    assert!(matches!(
        for_item(&pool, viewer, a, 0, None).await,
        Err(Error::Missing)
    ));
    assert_eq!(members(&pool, admin, id).await?, Some(vec![b, a]));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn empty_operations_still_require_a_live_admin_and_existing_collection(
    pool: PgPool,
) -> Result<(), Error> {
    let Fixture {
        admin, viewer, a, ..
    } = setup(&pool).await?;
    let id = create(&pool, admin, "Waiting", &[], false).await?;
    change(&pool, admin, id, &[], Change::Add).await?;
    assert_eq!(members(&pool, admin, id).await?, None);
    assert!(matches!(
        change(&pool, admin, Uuid::nil(), &[], Change::Add).await,
        Err(Error::Missing)
    ));
    for ids in [&[][..], &[a]] {
        assert!(matches!(
            create(&pool, viewer, "Denied", ids, false).await,
            Err(Error::Forbidden)
        ));
        assert!(matches!(
            change(&pool, viewer, id, ids, Change::Add).await,
            Err(Error::Forbidden)
        ));
    }
    assert_eq!(for_item(&pool, admin, a, 0, None).await?.total, 0);
    change(&pool, admin, id, &[a], Change::Add).await?;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(admin)
        .execute(&pool)
        .await?;
    assert!(matches!(
        change(&pool, admin, id, &[a], Change::Remove).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        create(&pool, admin, "Denied", &[], false).await,
        Err(Error::Forbidden)
    ));
    assert_eq!(members(&pool, admin, id).await?, None);
    assert_eq!(members(&pool, viewer, id).await?, Some(vec![a]));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn pages_keep_the_total_and_failed_batches_publish_nothing(
    pool: PgPool,
) -> Result<(), Error> {
    let Fixture { admin, a, b, .. } = setup(&pool).await?;
    for name in ["  ", "Bad\0Name", "Bad\nName"] {
        assert!(matches!(
            create(&pool, admin, name, &[a], false).await,
            Err(Error::Invalid)
        ));
    }
    let missing = Uuid::nil();
    assert!(matches!(
        create(&pool, admin, "Missing", &[a, missing], false).await,
        Err(Error::Missing)
    ));
    let z = create(&pool, admin, "Zinc", &[a], false).await?;
    let first = create(&pool, admin, "Amber", &[a], false).await?;
    for (operation, item) in [(Change::Add, b), (Change::Remove, a)] {
        assert!(matches!(
            change(&pool, admin, z, &[item, missing], operation).await,
            Err(Error::Missing)
        ));
    }
    assert_eq!(members(&pool, admin, z).await?, Some(vec![a]));
    for (start, limit, expected) in [
        (0, Some(1), vec![first]),
        (1, None, vec![z]),
        (0, Some(0), vec![]),
        (u32::MAX, None, vec![]),
    ] {
        let page = for_item(&pool, admin, a, start, limit).await?;
        assert_eq!(page.total, 2);
        assert_eq!(
            page.items.iter().map(|c| c.id).collect::<Vec<_>>(),
            expected
        );
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_series_keeps_its_place_while_its_only_episode_is_offline(
    pool: PgPool,
) -> Result<(), Error> {
    let Fixture { admin, a, .. } = setup(&pool).await?;
    let mut db = pool.acquire().await?;
    let library =
        sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES('Shows','shows') RETURNING id")
            .fetch_one(&mut *db)
            .await?;
    let series_id = catalog::create_item(&mut db, library, Item::Series, "Harbor").await?;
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
    let episode = catalog::create_item(
        &mut db,
        library,
        Item::Episode {
            season_id,
            number: 1,
        },
        "Sunset",
    )
    .await?;
    attach(&mut db, library, episode).await?;
    drop(db);

    let id = create(&pool, admin, "Across libraries", &[series_id, a], false).await?;
    assert_eq!(
        for_item(&pool, admin, series_id, 0, None).await?.items[0].id,
        id
    );
    for child in [episode, season_id] {
        assert!(matches!(
            change(&pool, admin, id, &[child], Change::Add).await,
            Err(Error::Missing)
        ));
    }
    sqlx::query("UPDATE media_files SET available=false WHERE library_id=$1")
        .bind(library)
        .execute(&pool)
        .await?;
    assert_eq!(members(&pool, admin, id).await?, Some(vec![a]));
    assert!(matches!(
        change(&pool, admin, id, &[series_id], Change::Remove).await,
        Err(Error::Missing)
    ));
    sqlx::query("UPDATE media_files SET available=true WHERE library_id=$1")
        .bind(library)
        .execute(&pool)
        .await?;
    assert_eq!(members(&pool, admin, id).await?, Some(vec![series_id, a]));
    Ok(())
}
