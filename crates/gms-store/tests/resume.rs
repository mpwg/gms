// SPDX-License-Identifier: AGPL-3.0-or-later

//! #43. Synthetic playback history for GetResumeItems in the Jellyfin
//! OpenAPI 12.4.0. GMS preserves one position and source per edition.

use gms_store::{
    catalog::{self, Item},
    next_up, progress,
    resume::{Filter, VideoKinds, page},
    user_data,
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

struct Episode {
    actor: Uuid,
    library: Uuid,
    series: Uuid,
    season: Uuid,
    id: Uuid,
}

impl Episode {
    async fn new(db: &mut PgConnection) -> sqlx::Result<Self> {
        let actor = sqlx::query_scalar(
            "INSERT INTO users(username,enabled) VALUES ('Robin',true) RETURNING id",
        )
        .fetch_one(&mut *db)
        .await?;
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES ('Library','shows') RETURNING id",
        )
        .fetch_one(&mut *db)
        .await?;
        sqlx::query("INSERT INTO library_grants(user_id,library_id) VALUES ($1,$2)")
            .bind(actor)
            .bind(library)
            .execute(&mut *db)
            .await?;
        let series = catalog::create_item(db, library, Item::Series, "Island").await?;
        let season = catalog::create_item(
            db,
            library,
            Item::Season {
                series_id: series,
                number: 2,
            },
            "Fall",
        )
        .await?;
        let id = catalog::create_item(
            db,
            library,
            Item::Episode {
                season_id: season,
                number: 3,
            },
            "Die Straße",
        )
        .await?;
        Ok(Self {
            actor,
            library,
            series,
            season,
            id,
        })
    }

    async fn source(
        &self,
        db: &mut PgConnection,
        edition: &str,
        file: &str,
    ) -> sqlx::Result<(Uuid, Uuid)> {
        let root = catalog::register_root(db, self.library, "/shows").await?;
        let cut = catalog::edition(db, self.id, edition).await?;
        let id = Uuid::new_v4();
        catalog::save_file(db, self.library, root, id, file).await?;
        catalog::link_file(db, cut, id).await?;
        Ok((cut, id))
    }

    async fn confirm(
        &self,
        db: &mut PgConnection,
        (edition, file): (Uuid, Uuid),
        ticks: i64,
    ) -> sqlx::Result<()> {
        sqlx::query(
            "INSERT INTO playback_sessions(user_id,item_id,edition_id,file_id,state,position_ticks,confirmation)
             VALUES ($1,$2,$3,$4,'stopped',$5,nextval('playback_confirmation'))",
        )
        .bind(self.actor)
        .bind(self.id)
        .bind(edition)
        .bind(file)
        .bind(ticks)
        .execute(db)
        .await?;
        Ok(())
    }

    async fn next_up(&self, pool: &PgPool) -> sqlx::Result<Vec<Uuid>> {
        let filter = next_up::Filter {
            series_id: None,
            parent_id: None,
            start_index: 0,
            limit: None,
            include_resumable: true,
            include_rewatching: false,
            count: true,
        };
        let result = next_up::episodes(pool, self.actor, &filter).await?;
        assert_eq!(result.total, result.items.len() as i64);
        Ok(result.items.into_iter().map(|entry| entry.id).collect())
    }

    async fn position(&self, pool: &PgPool) -> sqlx::Result<i64> {
        Ok(user_data::get(pool, self.actor, self.id)
            .await?
            .unwrap()
            .position_ticks)
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn latest_file_per_edition_carries_its_own_ticks_and_shared_item_history(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let ep = Episode::new(&mut db).await?;
    let earlier = ep.source(&mut db, "Broadcast", "Earlier.mp4").await?;
    let extended = ep.source(&mut db, "Extended", "Long.MP4").await?;
    let broadcast = ep.source(&mut db, "Broadcast", "New.Mkv").await?;
    ep.confirm(&mut db, earlier, 500).await?;
    ep.confirm(&mut db, extended, 300).await?;
    ep.confirm(&mut db, broadcast, 100).await?;
    sqlx::query("UPDATE media_files SET duration_ns=123456789 WHERE id=$1")
        .bind(broadcast.1)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "INSERT INTO user_item_data(user_id,item_id,is_favorite,play_count,played,last_played_at)
         VALUES ($1,$2,true,3,false,'2026-04-04 10:11:12.123456+02')",
    )
    .bind(ep.actor)
    .bind(ep.id)
    .execute(&mut *db)
    .await?;
    drop(db);

    user_data::rate(&pool, ep.actor, ep.id, Some(false))
        .await?
        .unwrap();
    let all = page(&pool, ep.actor, &Filter::default()).await?;
    assert_eq!(all.total, 2);
    assert_eq!(all.items.len(), 2);
    let first = &all.items[0];
    assert_eq!((first.edition_id, first.file_id), broadcast);
    assert_eq!(first.entry.id, ep.id);
    assert_eq!(first.entry.series_id, Some(ep.series));
    assert_eq!(first.entry.season_id, Some(ep.season));
    assert_eq!(first.data.item_id, ep.id);
    assert_eq!(first.data.likes, Some(false));
    assert_eq!(first.container, "mkv");
    assert_eq!(first.data.position_ticks, 100);
    assert_eq!(first.data.runtime_ticks, Some(1_234_567));
    assert!(first.data.is_favorite);
    assert!(!first.data.played);
    assert_eq!(first.data.play_count, 3);
    assert_eq!(
        first.data.last_played_date.as_deref(),
        Some("2026-04-04T08:11:12.123456Z")
    );
    let second = &all.items[1];
    assert_eq!(second.data.likes, Some(false));
    assert_eq!((second.edition_id, second.file_id), extended);
    assert_eq!(second.container, "mov,mp4,m4a,3gp,3g2,mj2");
    assert_eq!(second.data.position_ticks, 300);
    assert_eq!(second.data.runtime_ticks, None);

    sqlx::query("UPDATE user_item_data SET played=true WHERE user_id=$1 AND item_id=$2")
        .bind(ep.actor)
        .bind(ep.id)
        .execute(&pool)
        .await?;
    let rewatch = page(&pool, ep.actor, &Filter::default()).await?;
    assert_eq!(rewatch.items.len(), 2);
    assert!(rewatch.items.iter().all(|item| item.data.played));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn resume_totals_respect_video_kinds_even_for_an_empty_page(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let ep = Episode::new(&mut db).await?;
    let tv = ep.source(&mut db, "Broadcast", "TV.mkv").await?;
    ep.confirm(&mut db, tv, 30).await?;
    drop(db);

    for (kinds, total) in [
        (VideoKinds::Movies, 0),
        (VideoKinds::Neither, 0),
        (VideoKinds::Episodes, 1),
        (VideoKinds::Both, 1),
    ] {
        let filter = Filter {
            kinds,
            start_index: 1,
            limit: Some(1),
            ..Filter::default()
        };
        let result = page(&pool, ep.actor, &filter).await?;
        assert!(result.items.is_empty());
        assert_eq!(result.total, total, "{kinds:?}");
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn folded_search_and_ancestor_filters_count_editions_before_paging(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let ep = Episode::new(&mut db).await?;
    let older = ep.source(&mut db, "Broadcast", "TV.mkv").await?;
    let newer = ep.source(&mut db, "Extended", "Long.mp4").await?;
    ep.confirm(&mut db, older, 20).await?;
    ep.confirm(&mut db, newer, 15).await?;
    drop(db);

    for parent in [ep.library, ep.series, ep.season] {
        let filter = Filter {
            parent_id: Some(parent),
            search_term: Some("STRASSE"),
            kinds: VideoKinds::Both,
            start_index: 1,
            limit: Some(1),
        };
        let result = page(&pool, ep.actor, &filter).await?;
        assert_eq!(result.total, 2);
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].file_id, older.1);
    }
    for (start_index, limit) in [(0, Some(0)), (3, None), (u32::MAX, Some(1))] {
        let filter = Filter {
            start_index,
            limit,
            ..Filter::default()
        };
        let result = page(&pool, ep.actor, &filter).await?;
        assert_eq!(result.total, 2);
        assert!(result.items.is_empty());
    }
    for filter in [
        Filter {
            parent_id: Some(Uuid::nil()),
            ..Filter::default()
        },
        Filter {
            search_term: Some("%"),
            ..Filter::default()
        },
    ] {
        let result = page(&pool, ep.actor, &filter).await?;
        assert_eq!(result.total, 0);
        assert!(result.items.is_empty());
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn unsupported_containers_do_not_displace_playable_files(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let ep = Episode::new(&mut db).await?;
    let available = ep.source(&mut db, "Broadcast", "TV.mkv").await?;
    let unsupported = ep.source(&mut db, "Unrecognized", "Other.mkv.tmp").await?;
    ep.confirm(&mut db, available, 30).await?;
    ep.confirm(&mut db, unsupported, 60).await?;
    drop(db);

    let filter = Filter {
        limit: Some(1),
        ..Filter::default()
    };
    let result = page(&pool, ep.actor, &filter).await?;
    assert_eq!(result.total, 1);
    assert_eq!(result.items[0].file_id, available.1);
    assert_eq!(result.items[0].data.position_ticks, 30);
    assert_eq!(ep.position(&pool).await?, 30);
    assert_eq!(ep.next_up(&pool).await?, [ep.id]);
    let positions = progress::resume(&pool, ep.actor).await?;
    assert_eq!(positions.len(), 1);
    assert_eq!(positions[0].file_id, available.1);
    assert_eq!(positions[0].position_ticks, 30);
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_ignores_a_newer_unknown_format_in_the_same_edition(
    pool: PgPool,
) -> sqlx::Result<()> {
    let migrations = sqlx::migrate!();
    migrations.run_to(18, &pool).await?;
    let mut db = pool.acquire().await?;
    let ep = Episode::new(&mut db).await?;
    let tv = ep.source(&mut db, "Broadcast", "TV.mkv").await?;
    let temporary = ep.source(&mut db, "Broadcast", "Other.mkv.tmp").await?;
    assert_eq!(tv.0, temporary.0);
    ep.confirm(&mut db, tv, 30).await?;
    ep.confirm(&mut db, temporary, 60).await?;
    drop(db);

    migrations.run_to(19, &pool).await?;
    let positions: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT file_id, position_ticks FROM gms_current_positions($1, '{}'::uuid[])",
    )
    .bind(ep.actor)
    .fetch_all(&pool)
    .await?;
    assert_eq!(positions, [(tv.1, 30)]);

    // The current page also includes ratings introduced after migration 19.
    migrations.run(&pool).await?;
    let result = page(&pool, ep.actor, &Filter::default()).await?;
    assert_eq!(result.total, 1);
    assert_eq!(result.items[0].file_id, tv.1);
    assert_eq!(result.items[0].data.likes, None);
    assert_eq!(result.items[0].data.position_ticks, 30);
    assert_eq!(ep.position(&pool).await?, 30);
    assert_eq!(ep.next_up(&pool).await?, [ep.id]);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn unsupported_history_alone_cannot_start_a_show(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let ep = Episode::new(&mut db).await?;
    ep.source(&mut db, "Broadcast", "TV.mkv").await?;
    for path in ["Other.mkv.tmp", "season/.mp4"] {
        let unsupported = ep.source(&mut db, "Other", path).await?;
        ep.confirm(&mut db, unsupported, 60).await?;
    }
    drop(db);

    assert!(ep.next_up(&pool).await?.is_empty());
    assert_eq!(ep.position(&pool).await?, 0);
    assert_eq!(page(&pool, ep.actor, &Filter::default()).await?.total, 0);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn an_offline_or_unverified_latest_file_never_revives_an_older_position(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let ep = Episode::new(&mut db).await?;
    let earlier = ep.source(&mut db, "Broadcast", "TV.mkv").await?;
    let latest = ep.source(&mut db, "Broadcast", "New.mp4").await?;
    ep.confirm(&mut db, earlier, 30).await?;
    ep.confirm(&mut db, latest, 60).await?;
    drop(db);

    assert_eq!(ep.position(&pool).await?, 60);
    for (available, needs_review) in [(false, false), (true, true)] {
        sqlx::query("UPDATE media_files SET available=$2, needs_review=$3 WHERE id=$1")
            .bind(latest.1)
            .bind(available)
            .bind(needs_review)
            .execute(&pool)
            .await?;
        assert_eq!(page(&pool, ep.actor, &Filter::default()).await?.total, 0);
        assert_eq!(ep.position(&pool).await?, 0);
        assert!(ep.next_up(&pool).await?.is_empty());
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn revoked_access_resets_and_foreign_history_never_leak_into_a_page(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let ep = Episode::new(&mut db).await?;
    let active = ep.source(&mut db, "Broadcast", "TV.mkv").await?;
    let reset = ep.source(&mut db, "Extended", "Long.mp4").await?;
    let missing = ep.source(&mut db, "Cinema", "Gone.mkv").await?;
    ep.confirm(&mut db, active, 50).await?;
    ep.confirm(&mut db, reset, 30).await?;
    ep.confirm(&mut db, reset, 0).await?;
    ep.confirm(&mut db, missing, 20).await?;
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(missing.1)
        .execute(&mut *db)
        .await?;
    let other: Uuid = sqlx::query_scalar(
        "INSERT INTO users(username,enabled,role) VALUES ('Alex',true,'admin') RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    sqlx::query(
        "INSERT INTO user_item_data(user_id,item_id,is_favorite,play_count,played)
         VALUES ($1,$2,true,9,true)",
    )
    .bind(other)
    .bind(ep.id)
    .execute(&mut *db)
    .await?;
    drop(db);

    let filter = Filter::default();
    assert_eq!(page(&pool, other, &filter).await?.total, 0);
    let result = page(&pool, ep.actor, &filter).await?;
    assert_eq!(result.total, 1);
    assert_eq!(result.items.len(), 1);
    assert_eq!(result.items[0].file_id, active.1);
    let data = &result.items[0].data;
    assert_eq!(data.position_ticks, 50);
    assert!(!data.is_favorite);
    assert!(!data.played);
    assert_eq!(data.play_count, 0);
    assert_eq!(data.last_played_date, None);
    sqlx::query("DELETE FROM library_grants WHERE user_id=$1")
        .bind(ep.actor)
        .execute(&pool)
        .await?;
    let hidden = page(&pool, ep.actor, &filter).await?;
    assert_eq!(hidden.total, 0);
    assert!(hidden.items.is_empty());
    assert!(user_data::get(&pool, ep.actor, ep.id).await?.is_none());
    assert!(ep.next_up(&pool).await?.is_empty());
    assert!(progress::resume(&pool, ep.actor).await?.is_empty());
    Ok(())
}
