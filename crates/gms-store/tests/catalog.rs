// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::catalog::{
    Choice, ExternalId, Item, ItemKind, Track, TrackKind, choices, create_item, edition, find_item,
    link_file, register_root, save_external_id, save_file, save_track,
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

async fn library(db: &mut PgConnection, kind: &str) -> sqlx::Result<Uuid> {
    sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ('Example',$1) RETURNING id")
        .bind(kind)
        .fetch_one(db)
        .await
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn one_cut_offers_both_hd_and_4k_files(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let films = library(&mut db, "movies").await?;
    let root = register_root(&mut db, films, "/movies").await?;
    let movie = create_item(&mut db, films, Item::Movie, "River").await?;
    let cut = edition(&mut db, movie, "Theatrical").await?;
    let hd = Uuid::from_u128(1);
    let uhd = Uuid::from_u128(2);
    for (id, path) in [(hd, "River/1080p.mp4"), (uhd, "River/4K.mkv")] {
        save_file(&mut db, films, root, id, path).await?;
        link_file(&mut db, cut, id).await?;
    }
    assert_eq!(
        choices(&mut db, films, movie).await?,
        [
            Choice {
                edition_id: cut,
                edition_name: "Theatrical".into(),
                file_id: hd,
                root_id: root,
                relative_path: "River/1080p.mp4".into(),
            },
            Choice {
                edition_id: cut,
                edition_name: "Theatrical".into(),
                file_id: uhd,
                root_id: root,
                relative_path: "River/4K.mkv".into(),
            },
        ]
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn distinct_cuts_keep_their_ids_under_one_movie(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let films = library(&mut db, "movies").await?;
    let root = register_root(&mut db, films, "/movies").await?;
    let movie = create_item(&mut db, films, Item::Movie, "River").await?;
    let theatrical = edition(&mut db, movie, "Theatrical").await?;
    let extended = edition(&mut db, movie, "Extended").await?;
    assert_ne!(theatrical, extended);
    let first = Uuid::from_u128(1);
    let second = Uuid::from_u128(2);
    save_file(&mut db, films, root, first, "A/River.mkv").await?;
    save_file(&mut db, films, root, second, "B/River.mkv").await?;
    link_file(&mut db, theatrical, first).await?;
    link_file(&mut db, extended, second).await?;

    assert_eq!(edition(&mut db, movie, "Theatrical").await?, theatrical);
    assert_eq!(edition(&mut db, movie, "Extended").await?, extended);
    let selected: Vec<_> = choices(&mut db, films, movie)
        .await?
        .into_iter()
        .map(|choice| (choice.edition_id, choice.file_id))
        .collect();
    assert_eq!(selected, [(extended, second), (theatrical, first)]);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reporting_a_double_episode_twice_keeps_two_links(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let shows = library(&mut db, "shows").await?;
    let root = register_root(&mut db, shows, "/shows").await?;
    let series_id = create_item(&mut db, shows, Item::Series, "Harbor").await?;
    let season_id = create_item(
        &mut db,
        shows,
        Item::Season {
            series_id,
            number: 1,
        },
        "One",
    )
    .await?;
    let file = Uuid::from_u128(1);
    for _ in 0..2 {
        save_file(&mut db, shows, root, file, "Harbor/S01E03-E04.mkv").await?;
        for number in [3, 4] {
            let episode =
                create_item(&mut db, shows, Item::Episode { season_id, number }, "Part").await?;
            let cut = edition(&mut db, episode, "Broadcast").await?;
            link_file(&mut db, cut, file).await?;
        }
    }
    let links: Vec<(i32, Uuid)> = sqlx::query_as(
        "SELECT i.index_number, ef.file_id FROM items i JOIN editions e ON i.id=e.item_id
         JOIN edition_files ef ON e.id=ef.edition_id WHERE i.parent_id=$1 ORDER BY i.index_number",
    )
    .bind(season_id)
    .fetch_all(&mut *db)
    .await?;
    assert_eq!(links, [(3, file), (4, file)]);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn roots_require_absolute_normalized_paths(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let films = library(&mut db, "movies").await?;
    for path in [
        "",
        "relative",
        "/movies/../private",
        "/movies/.",
        "/movies/",
        "//movies",
    ] {
        let err = register_root(&mut db, films, path).await.unwrap_err();
        assert!(
            err.as_database_error().unwrap().is_check_violation(),
            "{path:?}"
        );
    }
    let root = register_root(&mut db, films, "/movies").await?;
    assert_eq!(register_root(&mut db, films, "/movies").await?, root);
    let other = library(&mut db, "movies").await?;
    assert!(register_root(&mut db, other, "/movies").await.is_err());
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn files_reject_paths_that_could_leave_their_root_or_alias_a_location(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let films = library(&mut db, "movies").await?;
    let root = register_root(&mut db, films, "/movies").await?;
    let file = Uuid::from_u128(1);
    for path in [
        "",
        "/River.mkv",
        "../River.mkv",
        "A/../River.mkv",
        "A/.",
        "A//B.mkv",
        "A/",
        "C:/River.mkv",
        r"..\River.mkv",
    ] {
        let err = save_file(&mut db, films, root, file, path)
            .await
            .unwrap_err();
        assert!(
            err.as_database_error().unwrap().is_check_violation(),
            "{path:?}"
        );
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn moving_a_file_preserves_links_without_matching_an_unrelated_file_by_name(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let films = library(&mut db, "movies").await?;
    let a = register_root(&mut db, films, "/a").await?;
    let b = register_root(&mut db, films, "/b").await?;
    let movie = create_item(&mut db, films, Item::Movie, "River").await?;
    let cut = edition(&mut db, movie, "Theatrical").await?;
    let file = Uuid::from_u128(1);
    let unrelated = Uuid::from_u128(2);
    save_file(&mut db, films, a, file, "River.mkv").await?;
    link_file(&mut db, cut, file).await?;
    let err = save_file(&mut db, films, a, unrelated, "River.mkv")
        .await
        .unwrap_err();
    assert!(err.as_database_error().unwrap().is_unique_violation());
    save_file(&mut db, films, b, unrelated, "River.mkv").await?;
    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(file)
        .execute(&mut *db)
        .await?;
    assert!(choices(&mut db, films, movie).await?.is_empty());
    save_file(&mut db, films, b, file, "Moved.mkv").await?;
    let selected = choices(&mut db, films, movie).await?;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].edition_id, cut);
    assert_eq!(selected[0].file_id, file);
    assert_eq!(selected[0].root_id, b);
    assert_eq!(selected[0].relative_path, "Moved.mkv");
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn parents_and_playable_items_must_match_their_kind_and_library(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let shows = library(&mut db, "shows").await?;
    let other_shows = library(&mut db, "shows").await?;
    let series_id = create_item(&mut db, shows, Item::Series, "Harbor").await?;
    assert!(
        create_item(&mut db, shows, Item::Movie, "River")
            .await
            .is_err()
    );
    assert!(edition(&mut db, series_id, "Broadcast").await.is_err());
    let child = Item::Season {
        series_id,
        number: 0,
    };
    assert!(
        create_item(&mut db, other_shows, child, "Specials")
            .await
            .is_err()
    );
    let season_id = create_item(&mut db, shows, child, "Specials").await?;
    assert!(
        create_item(&mut db, other_shows, child, "Wrong")
            .await
            .is_err()
    );
    assert!(
        create_item(
            &mut db,
            shows,
            Item::Episode {
                season_id: series_id,
                number: 1
            },
            "Wrong"
        )
        .await
        .is_err()
    );
    assert!(
        create_item(
            &mut db,
            shows,
            Item::Episode {
                season_id,
                number: -1
            },
            "Invalid"
        )
        .await
        .is_err()
    );
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn another_library_cannot_link_relocate_or_select_a_file(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let first = library(&mut db, "movies").await?;
    let other = library(&mut db, "movies").await?;
    let a = register_root(&mut db, first, "/a").await?;
    let b = register_root(&mut db, other, "/b").await?;
    let movie = create_item(&mut db, first, Item::Movie, "River").await?;
    let cut = edition(&mut db, movie, "Theatrical").await?;
    let foreign = create_item(&mut db, other, Item::Movie, "River").await?;
    let other_cut = edition(&mut db, foreign, "Theatrical").await?;
    let file = Uuid::from_u128(1);
    assert!(
        save_file(&mut db, first, b, file, "River.mkv")
            .await
            .is_err()
    );
    save_file(&mut db, first, a, file, "River.mkv").await?;
    link_file(&mut db, cut, file).await?;
    assert!(link_file(&mut db, other_cut, file).await.is_err());
    assert!(
        save_file(&mut db, other, b, file, "River.mkv")
            .await
            .is_err()
    );
    assert!(choices(&mut db, other, movie).await?.is_empty());
    assert_eq!(choices(&mut db, first, movie).await?.len(), 1);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn external_keys_distinguish_sources_instances_and_item_kinds(
    pool: PgPool,
) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let shows = library(&mut db, "shows").await?;
    let series_id = create_item(&mut db, shows, Item::Series, "Harbor").await?;
    let season = create_item(
        &mut db,
        shows,
        Item::Season {
            series_id,
            number: 1,
        },
        "One",
    )
    .await?;
    let second = create_item(&mut db, shows, Item::Series, "Harbor").await?;
    let third = create_item(&mut db, shows, Item::Series, "Harbor").await?;
    assert_ne!(series_id, second);
    let key = ExternalId {
        source: "archive",
        instance: "A",
        kind: ItemKind::Series,
        value: "42",
    };
    let entries = [
        (series_id, key),
        (
            second,
            ExternalId {
                instance: "B",
                ..key
            },
        ),
        (
            third,
            ExternalId {
                source: "index",
                ..key
            },
        ),
        (
            season,
            ExternalId {
                kind: ItemKind::Season,
                ..key
            },
        ),
    ];
    for (item, key) in entries {
        let id = save_external_id(&mut db, item, key).await?;
        assert_eq!(save_external_id(&mut db, item, key).await?, id);
    }
    assert!(save_external_id(&mut db, second, key).await.is_err());
    assert!(
        save_external_id(&mut db, season, ExternalId { value: "43", ..key })
            .await
            .is_err()
    );
    for (item, key) in entries {
        assert_eq!(find_item(&mut db, shows, key).await?, Some(item));
    }
    let other = library(&mut db, "shows").await?;
    assert_eq!(find_item(&mut db, other, key).await?, None);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn track_identity_is_scoped_to_the_file_and_track_number(pool: PgPool) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let films = library(&mut db, "movies").await?;
    let root = register_root(&mut db, films, "/movies").await?;
    let first = Uuid::from_u128(1);
    let second = Uuid::from_u128(2);
    save_file(&mut db, films, root, first, "A/River.mkv").await?;
    save_file(&mut db, films, root, second, "B/River.mkv").await?;
    let mut track = Track {
        number: 1,
        kind: TrackKind::Audio,
        codec: Some("aac"),
        profile: Some("LC"),
        language: None,
        name: Some("Stereo"),
        enabled: Some(true),
        original: None,
        is_default: Some(true),
        forced: Some(false),
        width: None,
        height: None,
        audio: Some(&gms_media::Audio {
            channels: Some(2),
            sample_rate: Some(48_000),
        }),
    };
    let id = save_track(&mut db, first, &track).await?;
    let read_audio = "SELECT channels,sample_rate FROM tracks WHERE id=$1";
    assert_eq!(
        sqlx::query_as::<_, (i64, i64)>(read_audio)
            .bind(id)
            .fetch_one(&mut *db)
            .await?,
        (2, 48_000)
    );
    assert_ne!(save_track(&mut db, second, &track).await?, id);
    track.language = Some("eng");
    track.audio = None;
    assert_eq!(save_track(&mut db, first, &track).await?, id);
    assert_eq!(
        sqlx::query_as::<_, (Option<i64>, Option<i64>)>(read_audio)
            .bind(id)
            .fetch_one(&mut *db)
            .await?,
        (None, None)
    );
    track.number = 2;
    assert_ne!(save_track(&mut db, first, &track).await?, id);
    let rows: Vec<(i64, String, String, bool, bool)> = sqlx::query_as(
        "SELECT number, codec, language, is_default, forced FROM tracks WHERE file_id=$1 ORDER BY number",
    ).bind(first).fetch_all(&mut *db).await?;
    assert_eq!(
        rows,
        [
            (1, "aac".into(), "eng".into(), true, false),
            (2, "aac".into(), "eng".into(), true, false),
        ]
    );
    Ok(())
}
