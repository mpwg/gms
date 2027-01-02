// SPDX-License-Identifier: AGPL-3.0-or-later

//! Personal events are re-read for the socket owner after the original commit.

use gms_store::{
    accounts,
    catalog::{self, Item},
    sessions::{self, Device, Session},
    user_changes,
    user_data::{self, Update},
};
use sqlx::PgPool;
use uuid::Uuid;

struct Show {
    owner: Uuid,
    library: Uuid,
    series: Uuid,
    season: Uuid,
    viewer: Session,
}

async fn show(pool: &PgPool) -> sqlx::Result<Show> {
    let owner = accounts::setup_admin(pool, "Owner", "fixture".into())
        .await
        .unwrap();
    let user = accounts::create_user(pool, owner, "Lee", "fixture".into())
        .await
        .unwrap();
    let viewer = sessions::authenticate(
        pool,
        "Lee",
        "fixture".into(),
        Device {
            id: "tv",
            name: "TV",
        },
    )
    .await
    .unwrap()
    .session;
    let library =
        sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ('TV','shows') RETURNING id")
            .fetch_one(pool)
            .await?;
    accounts::set_grant(pool, owner, user, library, true)
        .await
        .unwrap();
    let mut db = pool.acquire().await?;
    let root = catalog::register_root(&mut db, library, "/shows").await?;
    let series = catalog::create_item(&mut db, library, Item::Series, "Harbor").await?;
    let season = catalog::create_item(
        &mut db,
        library,
        Item::Season {
            series_id: series,
            number: 2,
        },
        "Two",
    )
    .await?;
    let next = catalog::create_item(
        &mut db,
        library,
        Item::Season {
            series_id: series,
            number: 3,
        },
        "Three",
    )
    .await?;
    let mut first = None;
    for (number, season_id) in [(1, season), (2, season), (3, next)] {
        let id = catalog::create_item(
            &mut db,
            library,
            Item::Episode { season_id, number },
            "Part",
        )
        .await?;
        first.get_or_insert(id);
        let edition = catalog::edition(&mut db, id, "Main").await?;
        let file = Uuid::new_v4();
        catalog::save_file(&mut db, library, root, file, &format!("part{number}.mp4")).await?;
        catalog::link_file(&mut db, edition, file).await?;
    }
    drop(db);
    user_data::update(
        pool,
        user,
        first.unwrap(),
        Update {
            played: Some(true),
            ..Update::default()
        },
    )
    .await?
    .unwrap();
    Ok(Show {
        owner,
        library,
        series,
        season,
        viewer,
    })
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn containers_count_visible_episodes_across_the_correct_seasons(
    pool: PgPool,
) -> sqlx::Result<()> {
    let Show {
        library,
        series,
        season,
        viewer,
        ..
    } = show(&pool).await?;
    let changed = user_changes::for_session(&pool, &viewer, season).await?;
    assert_eq!(changed.len(), 2);
    assert_eq!(changed[0].data.item_id, season);
    let own = changed[0].children.as_ref().unwrap();
    assert_eq!((own.total, own.unplayed), (2, 1));
    assert_eq!(changed[1].data.item_id, series);
    let parent = changed[1].children.as_ref().unwrap();
    assert_eq!((parent.total, parent.unplayed), (3, 2));
    let series_change = user_changes::for_session(&pool, &viewer, series).await?;
    assert_eq!(series_change[0].data.item_id, series);
    assert_eq!(series_change[1].data.item_id, library);
    let library_data = series_change[1].children.as_ref().unwrap();
    assert_eq!((library_data.total, library_data.unplayed), (3, 2));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn pending_item_id_cannot_outlive_a_library_grant_or_receiver(
    pool: PgPool,
) -> sqlx::Result<()> {
    let Show {
        owner,
        library,
        season,
        viewer,
        ..
    } = show(&pool).await?;
    assert!(
        !user_changes::for_session(&pool, &viewer, season)
            .await?
            .is_empty()
    );
    accounts::set_grant(&pool, owner, viewer.user_id, library, false)
        .await
        .unwrap();
    assert!(
        user_changes::for_session(&pool, &viewer, season)
            .await?
            .is_empty()
    );
    accounts::set_grant(&pool, owner, viewer.user_id, library, true)
        .await
        .unwrap();
    sessions::revoke(&pool, owner, viewer.id).await.unwrap();
    assert!(
        user_changes::for_session(&pool, &viewer, season)
            .await?
            .is_empty()
    );
    Ok(())
}
