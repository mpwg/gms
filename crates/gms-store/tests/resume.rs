// SPDX-License-Identifier: AGPL-3.0-or-later

//! #43. Synthetic playback history for GetResumeItems in the Jellyfin
//! OpenAPI 12.4.0. GMS preserves one position and source per edition.

use gms_store::{
    catalog::{self, Item},
    resume::{Filter, page},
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

    let all = page(&pool, ep.actor, &Filter::default()).await?;
    assert_eq!(all.total, 2);
    assert_eq!(all.items.len(), 2);
    let first = &all.items[0];
    assert_eq!((first.edition_id, first.file_id), broadcast);
    assert_eq!(first.entry.id, ep.id);
    assert_eq!(first.entry.series_id, Some(ep.series));
    assert_eq!(first.entry.season_id, Some(ep.season));
    assert_eq!(first.data.item_id, ep.id);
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
    Ok(())
}
