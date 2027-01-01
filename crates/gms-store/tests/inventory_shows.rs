// SPDX-License-Identifier: AGPL-3.0-or-later

//! #55. Seerr 3.5.2 requests seasons of the series in its Jellyfin 12.4.0
//! inventory. The same application grant must constrain episode lookups.

use gms_store::{
    api_keys::{self, Key, MasterKey},
    catalog::{self, Item},
    inventory::shows::{Episode, Season, episodes, seasons},
};
use sqlx::PgPool;
use uuid::Uuid;

struct Catalog<'a> {
    pool: &'a PgPool,
    actor: Uuid,
    key: Key,
    library: Uuid,
}

impl<'a> Catalog<'a> {
    async fn new(pool: &'a PgPool) -> Self {
        let actor = sqlx::query_scalar(
            "INSERT INTO users(username,role,enabled)
             VALUES (gen_random_uuid()::text,'admin',true) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES ('Shows','shows') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let master = MasterKey::new([7; 32]);
        api_keys::create(pool, actor, &master, "Seerr")
            .await
            .unwrap();
        let key = api_keys::list(pool, actor, &master)
            .await
            .unwrap()
            .pop()
            .unwrap();
        api_keys::set_catalog_libraries(pool, actor, key.id, &[library])
            .await
            .unwrap();
        Self {
            pool,
            actor,
            key,
            library,
        }
    }

    async fn item(&self, item: Item, name: &str) -> Uuid {
        catalog::create_item(
            &mut self.pool.acquire().await.unwrap(),
            self.library,
            item,
            name,
        )
        .await
        .unwrap()
    }

    async fn season(&self, series_id: Uuid, number: i32) -> Uuid {
        self.item(
            Item::Season { series_id, number },
            &format!("Season {number}"),
        )
        .await
    }

    async fn episode(&self, season_id: Uuid, number: i32) -> Uuid {
        self.item(
            Item::Episode { season_id, number },
            &format!("Episode {number}"),
        )
        .await
    }

    async fn attach(&self, item: Uuid, file: u128) -> Uuid {
        let mut db = self.pool.acquire().await.unwrap();
        let root =
            catalog::register_root(&mut db, self.library, &format!("/media/{}", self.library))
                .await
                .unwrap();
        let id = Uuid::from_u128(file);
        catalog::save_file(&mut db, self.library, root, id, &format!("{file}.mkv"))
            .await
            .unwrap();
        let edition = catalog::edition(&mut db, item, "Standard").await.unwrap();
        catalog::link_file(&mut db, edition, id).await.unwrap();
        id
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn season_and_episode_lists_are_scoped_ordered_and_deduplicated(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let series = c.item(Item::Series, "Wave").await;
    let other = c.item(Item::Series, "Sand").await;
    let first = c.season(series, 1).await;
    let specials = c.season(series, 0).await;
    let foreign = c.season(other, 1).await;
    let second = c.episode(first, 2).await;
    let start = c.episode(first, 1).await;
    let extra = c.episode(specials, 1).await;
    c.attach(second, 1).await;
    c.attach(start, 1).await;
    c.attach(start, 2).await;
    c.attach(extra, 3).await;
    c.attach(c.episode(foreign, 1).await, 4).await;
    let rows = seasons(&pool, c.key.id, series).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, specials);
    assert_eq!(
        rows[1],
        Season {
            id: first,
            name: "Season 1".into(),
            number: 1,
            series_id: series,
            series_name: "Wave".into()
        }
    );
    let all = episodes(&pool, c.key.id, series, None).await.unwrap();
    assert_eq!(
        all.iter().map(|e| e.id).collect::<Vec<_>>(),
        [extra, start, second]
    );
    let part = episodes(&pool, c.key.id, series, Some(first))
        .await
        .unwrap();
    assert_eq!(part, all[1..]);
    assert_eq!(
        part[0],
        Episode {
            id: start,
            name: "Episode 1".into(),
            number: 1,
            series_id: series,
            series_name: "Wave".into(),
            season_id: first,
            season_name: "Season 1".into(),
            season_number: 1,
            tvdb: None
        }
    );
    assert!(
        episodes(&pool, c.key.id, series, Some(foreign))
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn every_request_checks_the_key_and_the_library_of_the_requested_series(pool: PgPool) {
    let a = Catalog::new(&pool).await;
    let b = Catalog::new(&pool).await;
    let one = a.item(Item::Series, "Wave").await;
    let two = b.item(Item::Series, "Wave").await;
    let first = a.season(one, 1).await;
    let second = b.season(two, 1).await;
    a.attach(a.episode(first, 1).await, 1).await;
    b.attach(b.episode(second, 1).await, 2).await;
    let counts = async |key, show| {
        let seasons = seasons(&pool, key, show).await.unwrap();
        let episodes = episodes(&pool, key, show, None).await.unwrap();
        (seasons.len(), episodes.len())
    };
    assert_eq!(counts(a.key.id, one).await, (1, 1));
    assert_eq!(counts(b.key.id, two).await, (1, 1));
    for (key, show) in [
        (a.key.id, two),
        (b.key.id, one),
        (-1, one),
        (a.key.id, first),
    ] {
        assert_eq!(counts(key, show).await, (0, 0));
    }
    assert!(
        episodes(&pool, a.key.id, one, Some(second))
            .await
            .unwrap()
            .is_empty()
    );
    api_keys::set_catalog_libraries(&pool, a.actor, a.key.id, &[])
        .await
        .unwrap();
    assert_eq!(counts(a.key.id, one).await, (0, 0));
    api_keys::revoke(&pool, b.actor, &b.key.token)
        .await
        .unwrap();
    assert_eq!(counts(b.key.id, two).await, (0, 0));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_season_disappears_when_its_last_confirmed_episode_is_lost(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let series = c.item(Item::Series, "Wave").await;
    let first = c.season(series, 1).await;
    let hidden = c.season(series, 2).await;
    c.season(series, 3).await;
    let episode = c.episode(first, 1).await;
    c.attach(episode, 1).await;
    let unavailable = c.attach(c.episode(hidden, 1).await, 2).await;
    let review = c.attach(c.episode(hidden, 2).await, 3).await;
    let retired = c.attach(c.episode(hidden, 3).await, 4).await;
    sqlx::query("UPDATE media_files SET available=(id<>$1), needs_review=(id=$2)")
        .bind(unavailable)
        .bind(review)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE edition_files SET retired=true WHERE file_id=$1")
        .bind(retired)
        .execute(&pool)
        .await
        .unwrap();
    let visible = seasons(&pool, c.key.id, series).await.unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, first);
    let rows = episodes(&pool, c.key.id, series, None).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, episode);
    assert!(
        episodes(&pool, c.key.id, series, Some(hidden))
            .await
            .unwrap()
            .is_empty()
    );
    sqlx::query("UPDATE edition_files SET retired=true")
        .execute(&pool)
        .await
        .unwrap();
    assert!(seasons(&pool, c.key.id, series).await.unwrap().is_empty());
    assert!(
        episodes(&pool, c.key.id, series, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn tvdb_requires_one_canonical_episode_identifier(pool: PgPool) {
    let c = Catalog::new(&pool).await;
    let series = c.item(Item::Series, "Wave").await;
    let season = c.season(series, 1).await;
    let episode = c.episode(season, 1).await;
    c.attach(episode, 1).await;
    let add = async |item, source: &str, value: &str| {
        sqlx::query(
            "INSERT INTO external_ids(library_id,item_id,source,instance,kind,external_id)
             SELECT library_id,id,$2,'test',kind,$3 FROM items WHERE id=$1",
        )
        .bind(item)
        .bind(source)
        .bind(value)
        .execute(&pool)
        .await
        .unwrap();
    };
    let read = async || episodes(&pool, c.key.id, series, None).await.unwrap();
    add(series, "tvdb", "123").await;
    add(episode, "sonarr", "456").await;
    add(episode, "tvdb", "17").await;
    add(episode, "TvDB", "17").await;
    let rows = read().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].tvdb.as_deref(), Some("17"));
    add(episode, "TVDB", "18").await;
    for (n, value) in ["0", "-1", "007", "2147483648"].iter().enumerate() {
        let id = c.episode(season, n as i32 + 2).await;
        c.attach(id, n as u128 + 2).await;
        add(id, "tvdb", value).await;
    }
    let rows = read().await;
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|e| e.tvdb.is_none()));
}
