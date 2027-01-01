// SPDX-License-Identifier: AGPL-3.0-or-later

//! Resolve a single explicit episode marker within already identified shows.

use sqlx::PgConnection;
use uuid::Uuid;

fn number(value: &str) -> Option<i32> {
    if !(1..=3).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// Require a single standalone `S<season>E<episode>` token in the basename.
pub(crate) fn single(filename: &str) -> Option<(i32, i32)> {
    if filename.contains(['/', '\\']) {
        return None;
    }
    let mut slot = None;
    let mut words = filename
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .peekable();
    let digit = |c: char| c.is_ascii_digit();
    while let Some(word) = words.next() {
        // A separate E03 or a bare number after the marker may extend a range.
        if let Some(extra) = word.strip_prefix(['E', 'e'])
            && (extra.starts_with(digit) || (slot.is_some() && extra.is_empty()))
        {
            return None;
        }
        if let Some(marker) = word.strip_prefix(['S', 's'])
            && marker.starts_with(digit)
        {
            let (season, episode) = marker.split_once(['E', 'e'])?;
            let episode = number(episode)?;
            if slot.is_some()
                || episode == 0
                || words
                    .peek()
                    .is_some_and(|next| next.bytes().all(|b| b.is_ascii_digit()))
            {
                return None;
            }
            slot = Some((number(season)?, episode));
        }
    }
    slot
}

/// A season has one series parent and an episode one season parent. ANY
/// tests membership without multiplying rows for duplicate candidates.
pub(crate) async fn episodes(
    db: &mut PgConnection,
    library: Uuid,
    shows: &[Uuid],
    slot: (i32, i32),
) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT e.id FROM items s
         JOIN items e ON e.parent_id=s.id AND e.library_id=s.library_id
         WHERE s.library_id=$1 AND s.parent_id=ANY($2)
           AND s.kind='season' AND s.index_number=$3
           AND e.kind='episode' AND e.index_number=$4
         ORDER BY e.id",
    )
    .bind(library)
    .bind(shows)
    .bind(slot.0)
    .bind(slot.1)
    .fetch_all(db)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Item, create_item};
    use sqlx::PgPool;

    #[test]
    fn only_a_standalone_marker_identifies_a_slot() {
        for (name, slot) in [
            ("S01E02", (1, 2)),
            ("Wave (2020) - s0E1 - Pilot.mkv", (0, 1)),
            ("Wave.S00e007.1080p.mp4", (0, 7)),
            ("Line E - S02E03.mkv", (2, 3)),
            ("Été_[s012e003]_[tvdb-42].mkv", (12, 3)),
            ("S999E999.mkv", (999, 999)),
        ] {
            assert_eq!(single(name), Some(slot), "{name}");
        }
    }

    #[test]
    fn malformed_markers_and_non_episode_names_do_not_match() {
        for name in [
            "Movie (2020).mkv",
            "Wave.1x02.mkv",
            "S01E02/Film.mkv",
            "WaveS01E02.mkv",
            "ÉS01E02.mkv",
            "S01E02é.mkv",
            "S01E02a.mkv",
            "S01E0",
            "S01E000",
            "S0001E02",
            "S01E0002",
            "S1E",
            "SE2",
            "S01.E02",
            "S1E-2",
            "S01E02.S02E.mkv",
        ] {
            assert_eq!(single(name), None, "{name}");
        }
    }

    #[test]
    fn never_guess_one_episode_from_a_range_or_repeated_marker() {
        for marker in [
            "S01E02-E03",
            "S01E02E03",
            "S01E02-03",
            "S01E02 - E03",
            "S01E02 – 03",
            "S01E02 + e03",
            "S01E02_S01E03",
            "S01E02.S01E02",
            "S01E02-S02E01",
            "S01E02.03",
        ] {
            assert_eq!(single(&format!("Wave.{marker}.mkv")), None, "{marker}");
        }
    }

    async fn episode(
        db: &mut PgConnection,
        library: Uuid,
        series_id: Uuid,
        season: i32,
        number: i32,
    ) -> sqlx::Result<Uuid> {
        let season_id = create_item(
            db,
            library,
            Item::Season {
                series_id,
                number: season,
            },
            "Season",
        )
        .await?;
        create_item(db, library, Item::Episode { season_id, number }, "Episode").await
    }

    #[sqlx::test]
    #[ignore = "requires a disposable PostgreSQL cluster"]
    async fn only_exact_slots_in_candidate_shows_in_one_library_are_returned(
        pool: PgPool,
    ) -> sqlx::Result<()> {
        let mut db = pool.acquire().await?;
        let libraries: Vec<Uuid> = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES ('One','shows'), ('Two','shows') RETURNING id",
        )
        .fetch_all(&mut *db)
        .await?;
        let library = libraries[0];
        let first = create_item(&mut db, library, Item::Series, "A").await?;
        let second = create_item(&mut db, library, Item::Series, "B").await?;
        let unrelated = create_item(&mut db, library, Item::Series, "C").await?;
        let other = create_item(&mut db, libraries[1], Item::Series, "D").await?;
        let mut matches = [
            episode(&mut db, library, first, 1, 2).await?,
            episode(&mut db, library, second, 1, 2).await?,
        ];
        let special = episode(&mut db, library, first, 0, 2).await?;
        episode(&mut db, library, first, 1, 3).await?;
        episode(&mut db, library, unrelated, 1, 2).await?;
        episode(&mut db, libraries[1], other, 1, 2).await?;
        let candidates = [second, first, other, first];
        matches.sort_unstable();
        assert_eq!(
            episodes(&mut db, library, &candidates, (1, 2)).await?,
            matches
        );
        assert_eq!(
            episodes(&mut db, library, &candidates, (0, 2)).await?,
            [special]
        );
        assert!(episodes(&mut db, library, &[], (1, 2)).await?.is_empty());
        Ok(())
    }
}
