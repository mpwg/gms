// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_arr::hints::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::catalog::ItemKind;

/// Resolve one hint without choosing among matches or requiring a playable file.
pub(crate) async fn lookup(
    db: &mut PgConnection,
    library: Uuid,
    kind: ItemKind,
    value: Value<'_>,
) -> sqlx::Result<Vec<Uuid>> {
    let (source, external_id, managed_id) = match value {
        Value::TitleYear { title, year } => {
            return sqlx::query_scalar(
                r#"SELECT i.id FROM items i
                   LEFT JOIN premieres p ON p.item_id=i.id
                   WHERE i.library_id=$1 AND i.kind=$2
                     AND casefold(regexp_replace(i.name COLLATE "pg_unicode_fast",
                                                '^\s+|\s+$', '', 'g'))
                         = casefold($3::text COLLATE "pg_unicode_fast")
                     AND (extract(year FROM p.premiere_at AT TIME ZONE 'UTC')::integer=$4
                          OR EXISTS (SELECT FROM managed_titles t WHERE t.item_id=i.id AND t.year=$4))
                   ORDER BY i.id"#,
            )
            .bind(library)
            .bind(kind)
            .bind(title.trim())
            .bind(i32::from(year))
            .fetch_all(db)
            .await;
        }
        Value::Tmdb(id) => (
            "tmdb",
            id.to_string(),
            (kind == ItemKind::Movie).then_some(id),
        ),
        Value::Tvdb(id) => (
            "tvdb",
            id.to_string(),
            (kind == ItemKind::Series).then_some(id),
        ),
        Value::Imdb(id) => ("imdb", id.to_owned(), None),
    };

    sqlx::query_scalar(
        r#"SELECT item_id FROM external_ids
           WHERE library_id=$1 AND kind=$2 AND lower(source COLLATE "C")=$3 AND external_id=$4
           UNION
           SELECT item_id FROM managed_titles
           WHERE library_id=$1 AND kind=$2 AND provider=$5
           ORDER BY item_id"#,
    )
    .bind(library)
    .bind(kind)
    .bind(source)
    .bind(external_id)
    .bind(managed_id)
    .fetch_all(db)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{ExternalId, Item, create_item, save_external_id};
    use sqlx::PgPool;

    async fn library(db: &mut PgConnection, kind: &str) -> sqlx::Result<Uuid> {
        sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ('Test',$1) RETURNING id")
            .bind(kind)
            .fetch_one(db)
            .await
    }

    async fn managed(db: &mut PgConnection, item: Uuid, service: &str) -> sqlx::Result<()> {
        sqlx::query(
            "WITH manager AS (
                 INSERT INTO managed_instances(library_id,service)
                 SELECT library_id,$2 FROM items WHERE id=$1 RETURNING id
             )
             INSERT INTO managed_titles(library_id,instance_id,item_id,kind,path,year,provider)
             SELECT i.library_id,m.id,i.id,i.kind,'/media/Test',2023,42
             FROM items i CROSS JOIN manager m WHERE i.id=$1",
        )
        .bind(item)
        .bind(service)
        .execute(db)
        .await?;
        Ok(())
    }

    #[sqlx::test]
    #[ignore = "requires a disposable PostgreSQL cluster"]
    async fn movie_ids_keep_all_distinct_matches_in_one_library(pool: PgPool) -> sqlx::Result<()> {
        let mut db = pool.acquire().await?;
        let movies = library(&mut db, "movies").await?;
        let elsewhere = library(&mut db, "movies").await?;
        let first = create_item(&mut db, movies, Item::Movie, "First").await?;
        let second = create_item(&mut db, movies, Item::Movie, "Second").await?;
        let other = create_item(&mut db, elsewhere, Item::Movie, "Other").await?;
        managed(&mut db, first, "radarr").await?;
        managed(&mut db, other, "radarr").await?;
        assert_eq!(
            lookup(&mut db, movies, ItemKind::Movie, Value::Tmdb(42)).await?,
            [first]
        );
        for (item, source, instance, value) in [
            (first, "tmdb", "one", "42"),
            (second, "TmDb", "two", "42"),
            (second, "TmDb", "three", "42"),
            (other, "TmDb", "two", "42"),
            (second, "IMDb", "one", "tt0000042"),
        ] {
            save_external_id(
                &mut db,
                item,
                ExternalId {
                    source,
                    instance,
                    kind: ItemKind::Movie,
                    value,
                },
            )
            .await?;
        }

        let mut both = [first, second];
        both.sort();
        assert_eq!(
            lookup(&mut db, movies, ItemKind::Movie, Value::Tmdb(42)).await?,
            both
        );
        assert_eq!(
            lookup(&mut db, movies, ItemKind::Movie, Value::Imdb("tt0000042")).await?,
            [second]
        );
        assert!(
            lookup(&mut db, movies, ItemKind::Movie, Value::Tvdb(42))
                .await?
                .is_empty()
        );
        assert!(
            lookup(&mut db, movies, ItemKind::Movie, Value::Tmdb(43))
                .await?
                .is_empty()
        );
        Ok(())
    }

    #[sqlx::test]
    #[ignore = "requires a disposable PostgreSQL cluster"]
    async fn tvdb_keeps_series_and_season_ids_separate(pool: PgPool) -> sqlx::Result<()> {
        let mut db = pool.acquire().await?;
        let shows = library(&mut db, "shows").await?;
        let series = create_item(&mut db, shows, Item::Series, "Test").await?;
        managed(&mut db, series, "sonarr").await?;
        let season = create_item(
            &mut db,
            shows,
            Item::Season {
                series_id: series,
                number: 1,
            },
            "Test",
        )
        .await?;
        save_external_id(
            &mut db,
            season,
            ExternalId {
                source: "TVDB",
                instance: "one",
                kind: ItemKind::Season,
                value: "42",
            },
        )
        .await?;
        assert_eq!(
            lookup(&mut db, shows, ItemKind::Series, Value::Tvdb(42)).await?,
            [series]
        );
        assert_eq!(
            lookup(&mut db, shows, ItemKind::Season, Value::Tvdb(42)).await?,
            [season]
        );
        assert!(
            lookup(&mut db, shows, ItemKind::Series, Value::Tmdb(42))
                .await?
                .is_empty()
        );
        Ok(())
    }

    #[sqlx::test]
    #[ignore = "requires a disposable PostgreSQL cluster"]
    async fn exact_title_uses_managed_year_or_utc_premiere_without_playable_files(
        pool: PgPool,
    ) -> sqlx::Result<()> {
        let mut db = pool.acquire().await?;
        let movies = library(&mut db, "movies").await?;
        let elsewhere = library(&mut db, "movies").await?;
        let first = create_item(&mut db, movies, Item::Movie, "\tStraße\u{00a0}").await?;
        let second = create_item(&mut db, movies, Item::Movie, "Straße").await?;
        let longer = create_item(&mut db, movies, Item::Movie, "Straße II").await?;
        let other = create_item(&mut db, elsewhere, Item::Movie, "Straße").await?;
        for movie in [first, longer, other] {
            managed(&mut db, movie, "radarr").await?;
        }
        sqlx::query("SET TIME ZONE 'Pacific/Auckland'")
            .execute(&mut *db)
            .await?;
        sqlx::query("INSERT INTO premieres(item_id,premiere_at) VALUES ($1,'2024-01-01 01:00+02')")
            .bind(second)
            .execute(&mut *db)
            .await?;
        let title = |year| Value::TitleYear {
            title: " strasse ",
            year,
        };
        let mut both = [first, second];
        both.sort();
        assert_eq!(
            lookup(&mut db, movies, ItemKind::Movie, title(2023)).await?,
            both
        );
        assert!(
            lookup(&mut db, movies, ItemKind::Movie, title(2024))
                .await?
                .is_empty()
        );
        Ok(())
    }
}
