// SPDX-License-Identifier: AGPL-3.0-or-later

//! #55/#56. Synthetic Jellyfin 12.4.0 catalog pages for Seerr 3.5.2.
//! Each application key reads only its explicitly granted libraries.

use gms_store::{
    api_keys::{self, MasterKey},
    catalog::{self, Item},
    inventory::{Order, details, titles},
};
use sqlx::PgPool;
use uuid::Uuid;

struct Library<'a> {
    pool: &'a PgPool,
    actor: Uuid,
    key: i64,
    id: Uuid,
    root: Uuid,
}

impl<'a> Library<'a> {
    async fn new(pool: &'a PgPool, kind: &str) -> Self {
        let actor = sqlx::query_scalar(
            "INSERT INTO users(username,role,enabled)
             VALUES (gen_random_uuid()::text,'admin',true) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let id = sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ($1,$1) RETURNING id")
            .bind(kind)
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
            .last()
            .unwrap()
            .id;
        api_keys::set_catalog_libraries(pool, actor, key, &[id])
            .await
            .unwrap();
        let root = catalog::register_root(
            &mut pool.acquire().await.unwrap(),
            id,
            &format!("/media/{id}"),
        )
        .await
        .unwrap();
        Self {
            pool,
            actor,
            key,
            id,
            root,
        }
    }

    async fn item(&self, item: Item, name: &str) -> Uuid {
        catalog::create_item(&mut self.pool.acquire().await.unwrap(), self.id, item, name)
            .await
            .unwrap()
    }

    async fn attach(&self, item: Uuid, number: u128) -> Uuid {
        let mut db = self.pool.acquire().await.unwrap();
        let file = Uuid::from_u128(number);
        let edition = catalog::edition(&mut db, item, "Standard").await.unwrap();
        catalog::save_file(&mut db, self.id, self.root, file, &format!("{number}.mkv"))
            .await
            .unwrap();
        catalog::link_file(&mut db, edition, file).await.unwrap();
        file
    }

    async fn episode(&self, series_id: Uuid, number: i32) -> Uuid {
        let season_id = self
            .item(
                Item::Season {
                    series_id,
                    number: 1,
                },
                "First",
            )
            .await;
        self.item(Item::Episode { season_id, number }, "Episode")
            .await
    }

    async fn managed(&self, item: Uuid, year: i32, provider: i32) {
        sqlx::query(
            "WITH manager AS (
                INSERT INTO managed_instances(library_id,service)
                SELECT library_id,CASE kind WHEN 'movie' THEN 'radarr' ELSE 'sonarr' END
                FROM items WHERE id=$1 RETURNING id
             )
             INSERT INTO managed_titles(library_id,instance_id,item_id,kind,path,year,provider)
             SELECT i.library_id,m.id,i.id,i.kind,'/media/title',$2,$3
             FROM manager m,items i WHERE i.id=$1",
        )
        .bind(item)
        .bind(year)
        .bind(provider)
        .execute(self.pool)
        .await
        .unwrap();
    }

    async fn external(&self, item: Uuid, source: &str, value: &str) {
        sqlx::query(
            "INSERT INTO external_ids(library_id,item_id,source,instance,kind,external_id)
             SELECT library_id,id,$2,'test',kind,$3 FROM items WHERE id=$1",
        )
        .bind(item)
        .bind(source)
        .bind(value)
        .execute(self.pool)
        .await
        .unwrap();
    }
}

// Seerr 3.5.2 follows an inventory page with an Items request by ID.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn details_only_return_requested_titles_with_current_grants(pool: PgPool) {
    let a = Library::new(&pool, "movies").await;
    let b = Library::new(&pool, "movies").await;
    let shown = a.item(Item::Movie, "Blue").await;
    let other = a.item(Item::Movie, "Amber").await;
    let hidden = b.item(Item::Movie, "Secret").await;
    let absent = a.item(Item::Movie, "Missing").await;
    a.attach(shown, 1).await;
    a.attach(other, 2).await;
    b.attach(hidden, 3).await;
    a.managed(shown, 2018, 71).await;
    a.external(shown, "tmdb", "72").await;
    let ids = [hidden, shown, Uuid::nil(), shown, absent];
    let rows = details(&pool, a.key, &ids).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, shown);
    assert_eq!(rows[0].year, Some(2018));
    assert!(rows[0].tmdb.is_none());
    assert!(details(&pool, b.key, &[shown]).await.unwrap().is_empty());
    assert!(details(&pool, a.key, &[]).await.unwrap().is_empty());
    api_keys::set_catalog_libraries(&pool, a.actor, a.key, &[a.id, b.id])
        .await
        .unwrap();
    let both = details(&pool, a.key, &[shown, hidden, other])
        .await
        .unwrap();
    assert_eq!(
        both.iter().map(|t| t.id).collect::<Vec<_>>(),
        [shown, hidden, other]
    );
    api_keys::set_catalog_libraries(&pool, a.actor, a.key, &[])
        .await
        .unwrap();
    assert!(details(&pool, a.key, &ids).await.unwrap().is_empty());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn catalog_and_details_agree_on_latest_file_time_and_one_actual_video_size(pool: PgPool) {
    let lib = Library::new(&pool, "movies").await;
    let film = lib.item(Item::Movie, "Sky").await;
    let older = lib.attach(film, 1).await;
    let newer = lib.attach(film, 2).await;
    sqlx::query(
        "UPDATE media_files SET imported_at=CASE WHEN id=$1 THEN timestamptz '2018-01-02 01:00Z'
         ELSE timestamptz '2023-02-28 23:30:45.123456-02' END",
    )
    .bind(older)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tracks(file_id,number,kind,width,height,enabled) VALUES
         ($1,1,'video',1920,1080,NULL),($2,1,'video',2560,1440,true),($2,2,'video',3000,720,true),
         ($1,2,'audio',8192,4096,true),($1,3,'video',NULL,4096,true),
         ($1,4,'video',4294967295,4294967295,true),($1,5,'video',3840,2160,false)",
    )
    .bind(older)
    .bind(newer)
    .execute(&pool)
    .await
    .unwrap();
    let read = async || details(&pool, lib.key, &[film]).await.unwrap();
    let page = titles(&pool, lib.key, lib.id, Order::Latest, 0, None)
        .await
        .unwrap();
    let rows = read().await;
    assert_eq!(rows.len(), 1);
    for row in [&page.items[0], &rows[0]] {
        assert_eq!(row.created, "2023-03-01T01:30:45.123456Z");
        assert_eq!((row.width, row.height), (Some(2560), Some(1440)));
    }
    sqlx::query("UPDATE edition_files SET retired=true WHERE file_id=$1")
        .bind(newer)
        .execute(&pool)
        .await
        .unwrap();
    let rows = read().await;
    assert_eq!(rows[0].created, "2018-01-02T01:00:00.000000Z");
    assert_eq!((rows[0].width, rows[0].height), (Some(1920), Some(1080)));
    sqlx::query("UPDATE media_files SET needs_review=true WHERE id=$1")
        .bind(older)
        .execute(&pool)
        .await
        .unwrap();
    assert!(read().await.is_empty());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn series_details_use_the_newest_episode_date_without_its_video_dimensions(pool: PgPool) {
    let lib = Library::new(&pool, "shows").await;
    let series = lib.item(Item::Series, "Wave").await;
    let first = lib.episode(series, 1).await;
    lib.attach(first, 1).await;
    let next = lib.episode(series, 2).await;
    let latest = lib.attach(next, 2).await;
    sqlx::query(
        "UPDATE media_files SET imported_at=CASE WHEN id=$1 THEN timestamptz '2024-01-01 01:00Z'
         ELSE timestamptz '2022-01-01 01:00Z' END",
    )
    .bind(latest)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tracks(file_id,number,kind,width,height) VALUES ($1,1,'video',1920,1080)",
    )
    .bind(latest)
    .execute(&pool)
    .await
    .unwrap();
    let rows = details(&pool, lib.key, &[next, series, first])
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, series);
    assert_eq!(rows[0].created, "2024-01-01T01:00:00.000000Z");
    assert_eq!((rows[0].width, rows[0].height), (None, None));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn keys_cannot_count_or_read_another_library_even_with_the_same_app_name(pool: PgPool) {
    let a = Library::new(&pool, "movies").await;
    let b = Library::new(&pool, "movies").await;
    let one = a.item(Item::Movie, "Blue").await;
    let two = b.item(Item::Movie, "Blue").await;
    a.attach(one, 1).await;
    b.attach(two, 2).await;
    let read = async |key, id| titles(&pool, key, id, Order::Name, 0, None).await.unwrap();
    assert_eq!(read(a.key, a.id).await.total, 1);
    assert_eq!(read(b.key, b.id).await.items[0].id, two);
    for (key, library) in [(a.key, b.id), (b.key, a.id), (-1, a.id)] {
        let page = read(key, library).await;
        assert_eq!(page.total, 0);
        assert!(page.items.is_empty());
    }
    api_keys::set_catalog_libraries(&pool, a.actor, a.key, &[])
        .await
        .unwrap();
    assert_eq!(read(a.key, a.id).await.total, 0);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn name_pages_count_distinct_movies_and_preserve_the_total_beyond_the_end(pool: PgPool) {
    let lib = Library::new(&pool, "movies").await;
    let last = lib.item(Item::Movie, "Blue").await;
    let a = lib.item(Item::Movie, "Amber").await;
    let b = lib.item(Item::Movie, "Amber").await;
    lib.attach(last, 1).await;
    lib.attach(last, 2).await;
    lib.attach(a, 3).await;
    lib.attach(b, 4).await;
    let page = async |start, limit| {
        titles(&pool, lib.key, lib.id, Order::Name, start, Some(limit))
            .await
            .unwrap()
    };
    let rows = page(0, 2).await;
    assert_eq!(rows.total, 3);
    assert_eq!(
        rows.items.iter().map(|t| t.id).collect::<Vec<_>>(),
        [a.min(b), a.max(b)]
    );
    let rows = page(2, 2).await;
    assert_eq!(rows.items.len(), 1);
    let row = &rows.items[0];
    assert_eq!(row.id, last);
    assert_eq!(row.library_id, lib.id);
    assert_eq!(row.kind, "movie");
    assert_eq!(row.name, "Blue");
    assert_eq!(row.year, None);
    assert!(row.tvdb.is_none() && row.tmdb.is_none());
    for (start, limit) in [(0, 0), (3, 2), (u32::MAX, 1)] {
        let empty = page(start, limit).await;
        assert!(empty.items.is_empty());
        assert_eq!(empty.total, 3);
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn latest_uses_only_active_episode_imports_and_ignores_rescans(pool: PgPool) {
    let lib = Library::new(&pool, "shows").await;
    let a = lib.item(Item::Series, "Amber").await;
    let b = lib.item(Item::Series, "Blue").await;
    lib.item(Item::Series, "Empty").await;
    let first = lib.episode(a, 1).await;
    let latest = async || {
        let page = titles(&pool, lib.key, lib.id, Order::Latest, 0, None)
            .await
            .unwrap();
        assert!(page.items.iter().all(|t| t.kind == "series"));
        page.items.into_iter().map(|t| t.id).collect::<Vec<_>>()
    };
    assert!(latest().await.is_empty());
    let old = lib.attach(first, 1).await;
    assert_eq!(latest().await, [a]);
    let second = lib.episode(b, 1).await;
    let blue = lib.attach(second, 2).await;
    // Fixed dates separate the old imports without relying on clock precision.
    sqlx::query("UPDATE media_files SET imported_at='2001-01-01 00:00Z'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(latest().await, [a.min(b), a.max(b)]);
    sqlx::query("UPDATE media_files SET imported_at='2002-01-01 00:00Z' WHERE id=$1")
        .bind(blue)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(latest().await, [b, a]);
    lib.attach(first, 1).await;
    assert_eq!(latest().await, [b, a]);
    let recent = lib.attach(lib.episode(a, 2).await, 3).await;
    assert_eq!(latest().await, [a, b]);
    sqlx::query("UPDATE media_files SET needs_review=true WHERE id=$1")
        .bind(recent)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(latest().await, [b, a]);
    sqlx::query("UPDATE edition_files SET retired=true WHERE file_id=$1")
        .bind(old)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(latest().await, [b]);
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(blue)
        .execute(&pool)
        .await
        .unwrap();
    assert!(latest().await.is_empty());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_consistent_public_evidence_reaches_the_title(pool: PgPool) {
    let films = Library::new(&pool, "movies").await;
    let film = films.item(Item::Movie, "One").await;
    films.attach(film, 1).await;
    films.managed(film, 2019, 14).await;
    films.external(film, "TmDB", "14").await;
    films.external(film, "TVDB", "23").await;
    let read = async || {
        titles(&pool, films.key, films.id, Order::Name, 0, None)
            .await
            .unwrap()
            .items
    };
    let rows = read().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].year, Some(2019));
    assert_eq!(rows[0].tmdb.as_deref(), Some("14"));
    assert_eq!(rows[0].tvdb.as_deref(), Some("23"));
    films.managed(film, 2020, 15).await;
    let rows = read().await;
    assert_eq!(rows[0].year, None);
    assert_eq!(rows[0].tmdb, None);
    assert_eq!(rows[0].tvdb.as_deref(), Some("23"));
    films.external(film, "tvdb", "24").await;
    assert!(read().await[0].tvdb.is_none());

    let shows = Library::new(&pool, "shows").await;
    let series = shows.item(Item::Series, "Two").await;
    let episode = shows.episode(series, 1).await;
    shows.attach(episode, 2).await;
    shows.managed(series, 2021, 42).await;
    shows.external(series, "sonarr", "99").await;
    shows.external(episode, "tmdb", "33").await;
    let page = titles(&pool, shows.key, shows.id, Order::Name, 0, None)
        .await
        .unwrap();
    assert_eq!(page.items[0].tvdb.as_deref(), Some("42"));
    assert!(page.items[0].tmdb.is_none());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_or_private_numbers_never_substitute_for_provider_ids(pool: PgPool) {
    let lib = Library::new(&pool, "movies").await;
    let numbers = ["0", "-1", "+1", "01", "2147483648", "unknown", "17\n"];
    for (index, value) in numbers.iter().enumerate() {
        let movie = lib.item(Item::Movie, "Movie (1998)").await;
        lib.attach(movie, index as u128 + 1).await;
        lib.external(movie, "tmdb", value).await;
        lib.external(movie, "radarr", &(index + 1).to_string())
            .await;
        lib.external(movie, "plex", &(index + 1).to_string()).await;
        sqlx::query("INSERT INTO premieres(item_id,premiere_at) VALUES ($1,'2024-01-01 01:00+02')")
            .bind(movie)
            .execute(&pool)
            .await
            .unwrap();
    }
    let rows = titles(&pool, lib.key, lib.id, Order::Name, 0, None)
        .await
        .unwrap()
        .items;
    assert_eq!(rows.len(), numbers.len());
    for row in rows {
        assert_eq!(row.year, Some(2023));
        assert!(row.tvdb.is_none() && row.tmdb.is_none());
    }
}
