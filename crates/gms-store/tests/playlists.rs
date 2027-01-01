// SPDX-License-Identifier: AGPL-3.0-or-later

//! #89. Jellyfin 12.4.0 reference order and sharing with synthetic films.

use gms_store::{
    accounts,
    catalog::{self, Item},
    playlists::{Changes, Edit, Error, Share, create, edit, page, read, share, update},
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

struct Fixture {
    owner: Uuid,
    other: Uuid,
    library: Uuid,
    films: [Uuid; 3],
    hidden: Uuid,
}

async fn movie(db: &mut PgConnection, library: Uuid, name: &str) -> sqlx::Result<Uuid> {
    let item = catalog::create_item(db, library, Item::Movie, name).await?;
    let root = catalog::register_root(db, library, &format!("/library/{library}")).await?;
    let file = Uuid::new_v4();
    catalog::save_file(db, library, root, file, &format!("{name}.mkv")).await?;
    let edition = catalog::edition(db, item, "Standard").await?;
    catalog::link_file(db, edition, file).await?;
    Ok(item)
}

async fn fixture(pool: &PgPool) -> sqlx::Result<Fixture> {
    let mut db = pool.acquire().await?;
    let (owner, other, library, private) = sqlx::query_as(
        "WITH people AS (
            INSERT INTO users(username,role,enabled) VALUES('Owner','admin',true),('Other','user',true)
            RETURNING id,role
         ), folders AS (
            INSERT INTO libraries(name,kind) VALUES('Common','movies'),('Private','movies')
            RETURNING id,name
         )
         SELECT (SELECT id FROM people WHERE role='admin'),(SELECT id FROM people WHERE role='user'),
                (SELECT id FROM folders WHERE name='Common'),(SELECT id FROM folders WHERE name='Private')",
    ).fetch_one(&mut *db).await?;
    sqlx::query("INSERT INTO library_grants VALUES ($1,$2)")
        .bind(other)
        .bind(library)
        .execute(&mut *db)
        .await?;
    let films = [
        movie(&mut db, library, "A").await?,
        movie(&mut db, library, "B").await?,
        movie(&mut db, library, "C").await?,
    ];
    let hidden = movie(&mut db, private, "Hidden").await?;
    Ok(Fixture {
        owner,
        other,
        library,
        films,
        hidden,
    })
}

fn list(items: &[Uuid]) -> Changes {
    Changes {
        name: Some("Three films".into()),
        items: Some(items.to_vec()),
        ..Changes::default()
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn playlist_page_counts_visible_occurrences_before_paging(pool: PgPool) -> Result<(), Error> {
    let Fixture {
        owner,
        other,
        films: [a, b, _],
        hidden,
        library,
    } = fixture(&pool).await?;
    let id = create(&pool, owner, list(&[hidden, b, b, hidden, a])).await?;
    let initial = page(&pool, owner, id, 0, Some(1)).await?;
    assert_eq!(initial.total, 5);
    assert_eq!(initial.items[0].id, hidden);
    assert!(matches!(
        page(&pool, other, id, 0, None).await,
        Err(Error::Missing)
    ));
    share(&pool, owner, id, other, Some(false)).await?;
    let private = sqlx::query_scalar("SELECT library_id FROM items WHERE id=$1")
        .bind(hidden)
        .fetch_one(&pool)
        .await?;
    accounts::set_grant(&pool, owner, other, private, true)
        .await
        .unwrap();
    assert_eq!(
        page(&pool, other, id, 0, Some(1)).await?.items[0].id,
        hidden
    );
    accounts::set_grant(&pool, owner, other, private, false)
        .await
        .unwrap();
    for (start, limit, expected) in [
        (0, Some(1), vec![b]),
        (0, None, vec![b, b, a]),
        (1, Some(2), vec![b, a]),
        (0, Some(0), vec![]),
        (u32::MAX, None, vec![]),
    ] {
        let visible = page(&pool, other, id, start, limit).await?;
        assert_eq!(visible.total, 3);
        assert_eq!(
            visible.items.iter().map(|item| item.id).collect::<Vec<_>>(),
            expected
        );
    }
    accounts::set_grant(&pool, owner, other, library, false)
        .await
        .unwrap();
    let empty = page(&pool, other, id, 0, None).await?;
    assert_eq!(empty.total, 0);
    assert!(empty.items.is_empty());
    share(&pool, owner, id, other, None).await?;
    assert!(matches!(
        page(&pool, other, id, 0, None).await,
        Err(Error::Missing)
    ));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn playlist_page_projects_current_catalog_metadata(pool: PgPool) -> Result<(), Error> {
    let Fixture {
        owner,
        films: [a, ..],
        library,
        ..
    } = fixture(&pool).await?;
    let id = create(&pool, owner, list(&[a])).await?;
    sqlx::query(
        "WITH manager AS (
             INSERT INTO managed_instances(library_id,service) VALUES ($1,'radarr') RETURNING id
         )
         INSERT INTO managed_titles(library_id,instance_id,item_id,kind,path,year,sort_title,genres)
         SELECT $1,id,$2,'movie','/library/A',2025,'The River',ARRAY['Drama'] FROM manager",
    )
    .bind(library)
    .bind(a)
    .execute(&pool)
    .await?;
    let visible = page(&pool, owner, id, 0, None).await?;
    assert_eq!(visible.items.len(), 1);
    let movie = &visible.items[0];
    assert_eq!(movie.name, "A");
    assert_eq!(movie.sort_name.as_deref(), Some("river"));
    assert_eq!(movie.production_year, Some(2025));
    assert_eq!(movie.genres, ["Drama"]);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn playlist_removal_miss_keeps_existing_row_versions(pool: PgPool) -> Result<(), Error> {
    let Fixture {
        owner,
        other,
        films: [a, b, ..],
        hidden,
        ..
    } = fixture(&pool).await?;
    let id = create(&pool, owner, list(&[a, hidden, b])).await?;
    share(&pool, owner, id, other, Some(true)).await?;
    let remove = async || edit(&pool, other, id, Edit::Remove(vec![b, hidden])).await;
    remove().await?;
    assert_eq!(read(&pool, owner, id).await?.items, [a, hidden]);
    // PostgreSQL assigns a new xmin even if a rewrite recreates identical rows.
    let versions = async || {
        sqlx::query_scalar::<_, String>(
            "SELECT xmin::text FROM playlist_items WHERE playlist_id=$1 ORDER BY position",
        )
        .bind(id)
        .fetch_all(&pool)
        .await
    };
    let after_removal = versions().await?;
    remove().await?;
    assert_eq!(versions().await?, after_removal);
    Ok(())
}

fn add(ids: &[Uuid], position: Option<u32>) -> Edit {
    Edit::Add {
        ids: ids.to_vec(),
        position,
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn move_and_insert_by_media_id_preserve_duplicates_and_remove_all(
    pool: PgPool,
) -> Result<(), Error> {
    let Fixture {
        owner,
        films: [a, b, c],
        ..
    } = fixture(&pool).await?;
    let id = create(&pool, owner, list(&[a, b, c])).await?;
    let initial = read(&pool, owner, id).await?;
    assert_eq!(initial.id, id);
    assert_eq!(initial.owner, owner);
    assert_eq!(initial.name, "Three films");
    assert_eq!(initial.items, [a, b, c]);
    assert!(!initial.public);
    edit(&pool, owner, id, Edit::Move { item: c, index: 0 }).await?;
    assert_eq!(read(&pool, owner, id).await?.items, [c, a, b]);
    edit(&pool, owner, id, add(&[c], Some(1))).await?;
    assert_eq!(read(&pool, owner, id).await?.items, [c, c, a, b]);
    for _ in 0..2 {
        edit(&pool, owner, id, Edit::Remove(vec![c])).await?;
        assert_eq!(read(&pool, owner, id).await?.items, [a, b]);
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn viewers_cannot_delete_or_replace_titles_or_grant_edit_access(
    pool: PgPool,
) -> Result<(), Error> {
    let f = fixture(&pool).await?;
    let id = create(&pool, f.owner, list(&f.films)).await?;
    assert!(matches!(
        read(&pool, f.other, id).await,
        Err(Error::Missing)
    ));
    share(&pool, f.owner, id, f.other, Some(false)).await?;
    assert_eq!(read(&pool, f.other, id).await?.items, f.films);
    assert!(matches!(
        edit(&pool, f.other, id, Edit::Remove(vec![f.films[1]])).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        update(
            &pool,
            f.other,
            id,
            Changes {
                items: Some(Vec::new()),
                ..Default::default()
            }
        )
        .await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        share(&pool, f.other, id, f.other, Some(true)).await,
        Err(Error::Forbidden)
    ));
    share(&pool, f.owner, id, f.other, None).await?;
    assert!(matches!(
        read(&pool, f.other, id).await,
        Err(Error::Missing)
    ));
    update(
        &pool,
        f.owner,
        id,
        Changes {
            public: Some(true),
            ..Default::default()
        },
    )
    .await?;
    let visitor = read(&pool, f.other, id).await?;
    assert!(visitor.public);
    assert!(visitor.shares.is_empty());
    assert!(matches!(
        edit(&pool, f.other, id, Edit::Remove(f.films.to_vec())).await,
        Err(Error::Forbidden)
    ));
    assert_eq!(read(&pool, f.owner, id).await?.items, f.films);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn edits_only_affect_the_editors_currently_visible_sequence(
    pool: PgPool,
) -> Result<(), Error> {
    let Fixture {
        owner,
        other,
        library,
        films: [a, b, c],
        hidden,
    } = fixture(&pool).await?;
    let grant = Share {
        user_id: other,
        can_edit: true,
    };
    let id = create(
        &pool,
        owner,
        Changes {
            shares: Some(vec![grant]),
            ..list(&[a, hidden, b, hidden])
        },
    )
    .await?;
    assert_eq!(read(&pool, owner, id).await?.shares, [grant]);
    let second = sqlx::query_scalar(
        "INSERT INTO users(username,enabled) VALUES ('Second',true) RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    share(&pool, owner, id, second, Some(false)).await?;
    let view = read(&pool, other, id).await?;
    assert_eq!(view.owner, owner);
    assert_eq!(view.shares, [grant]);
    assert_eq!(view.items, [a, b]);
    edit(&pool, other, id, Edit::Move { item: b, index: 0 }).await?;
    assert_eq!(read(&pool, owner, id).await?.items, [b, hidden, a, hidden]);
    edit(&pool, other, id, Edit::Remove(vec![hidden])).await?;
    assert!(matches!(
        edit(&pool, other, id, add(&[c, hidden], None)).await,
        Err(Error::Invalid)
    ));
    assert_eq!(read(&pool, other, id).await?.items, [b, a]);
    update(
        &pool,
        other,
        id,
        Changes {
            items: Some(vec![c, a]),
            ..Default::default()
        },
    )
    .await?;
    assert!(matches!(
        update(
            &pool,
            other,
            id,
            Changes {
                public: Some(true),
                ..Default::default()
            }
        )
        .await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        update(
            &pool,
            other,
            id,
            Changes {
                shares: Some(Vec::new()),
                ..Default::default()
            }
        )
        .await,
        Err(Error::Forbidden)
    ));
    accounts::set_grant(&pool, owner, other, library, false)
        .await
        .unwrap();
    assert!(read(&pool, other, id).await?.items.is_empty());
    edit(&pool, other, id, Edit::Remove(vec![c, a])).await?;
    assert_eq!(read(&pool, owner, id).await?.items, [c, hidden, a, hidden]);
    share(&pool, owner, id, other, Some(false)).await?;
    assert!(matches!(
        edit(&pool, other, id, Edit::Remove(vec![a])).await,
        Err(Error::Forbidden)
    ));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_changes_roll_back_the_whole_update(pool: PgPool) -> Result<(), Error> {
    let f = fixture(&pool).await?;
    let id = create(&pool, f.other, list(&f.films)).await?;
    let initial = read(&pool, f.other, id).await?;
    let viewer = Share {
        user_id: f.owner,
        can_edit: false,
    };
    for changes in [
        Changes {
            name: Some("  ".into()),
            ..Default::default()
        },
        Changes {
            name: Some("Hidden".into()),
            public: Some(true),
            items: Some(vec![f.hidden]),
            ..Default::default()
        },
        Changes {
            shares: Some(vec![viewer, viewer]),
            ..list(&[])
        },
        Changes {
            shares: Some(vec![
                viewer,
                Share {
                    user_id: Uuid::nil(),
                    can_edit: true,
                },
            ]),
            ..list(&[])
        },
    ] {
        assert!(matches!(
            update(&pool, f.other, id, changes).await,
            Err(Error::Invalid)
        ));
        assert_eq!(read(&pool, f.other, id).await?, initial);
    }
    assert!(matches!(
        edit(
            &pool,
            f.other,
            id,
            Edit::Move {
                item: f.films[0],
                index: 3
            }
        )
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        edit(&pool, f.other, id, add(&f.films, Some(4))).await,
        Err(Error::Invalid)
    ));
    assert_eq!(read(&pool, f.other, id).await?, initial);
    assert!(matches!(
        read(&pool, f.owner, id).await,
        Err(Error::Missing)
    ));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn disabled_accounts_have_no_playlist_access_even_as_owner(
    pool: PgPool,
) -> Result<(), Error> {
    let f = fixture(&pool).await?;
    let id = create(&pool, f.other, list(&f.films)).await?;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(f.other)
        .execute(&pool)
        .await?;
    assert!(matches!(
        read(&pool, f.other, id).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        edit(&pool, f.other, id, Edit::Remove(f.films.to_vec())).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        create(&pool, f.other, list(&[])).await,
        Err(Error::Forbidden)
    ));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn concurrent_appends_keep_both_edits(pool: PgPool) -> Result<(), Error> {
    let f = fixture(&pool).await?;
    let [a, b, c] = f.films;
    let id = create(&pool, f.owner, list(&[a])).await?;
    share(&pool, f.owner, id, f.other, Some(true)).await?;
    tokio::try_join!(
        edit(&pool, f.owner, id, add(&[b], None)),
        edit(&pool, f.other, id, add(&[c], None))
    )?;
    let result = read(&pool, f.owner, id).await?.items;
    assert!(result == [a, b, c] || result == [a, c, b]);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn removing_one_visible_title_leaves_the_remaining_order_intact(
    pool: PgPool,
) -> Result<(), Error> {
    let Fixture {
        owner,
        other,
        films: [a, b, c],
        hidden,
        ..
    } = fixture(&pool).await?;
    let id = create(&pool, owner, list(&[a, hidden, b, c])).await?;
    share(&pool, owner, id, other, Some(true)).await?;
    edit(&pool, other, id, Edit::Remove(vec![a, hidden])).await?;
    assert_eq!(read(&pool, owner, id).await?.items, [hidden, b, c]);
    assert_eq!(read(&pool, other, id).await?.items, [b, c]);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn inserting_before_the_first_visible_title_keeps_other_titles_in_order(
    pool: PgPool,
) -> Result<(), Error> {
    let Fixture {
        owner,
        other,
        films: [a, b, c],
        hidden,
        ..
    } = fixture(&pool).await?;
    let id = create(&pool, owner, list(&[a, hidden, b])).await?;
    share(&pool, owner, id, other, Some(true)).await?;
    edit(&pool, other, id, add(&[c], Some(0))).await?;
    assert_eq!(read(&pool, owner, id).await?.items, [c, a, hidden, b]);
    assert_eq!(read(&pool, other, id).await?.items, [c, a, b]);
    Ok(())
}
