// SPDX-License-Identifier: AGPL-3.0-or-later

//! GMS #49. Synthetic SeriesResource, EpisodeResource and EpisodeFileResource
//! arrays from Sonarr v4.0.20.3014's public API v3 schemas.
//! https://raw.githubusercontent.com/Sonarr/Sonarr/v4.0.20.3014/src/Sonarr.Api.V3/openapi.json

use std::fs;

use gms_arr::SnapshotError;
use gms_store::{
    accounts, browse,
    catalog::{self, ExternalId, ItemKind},
    managed::{self, Report, Service},
    progress::{self, Event, Playback},
    scan::scan_root,
    sessions::{self, Device},
    user_data::{self, Update},
};
use sqlx::PgPool;
use tempfile::TempDir;
use uuid::Uuid;

// Matroska v4 with track 1, two-channel Opus and no declared duration.
const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
                  \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
                  \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
                  \xe1\x83\x9f\x81\x02";

const ORIGINAL: &str = "Wave/S09E14.mkv";
const EPISODES: &[u8] = br#"[
    {"id":22,"seriesId":7,"seasonNumber":1,"episodeNumber":2,"title":"Two","episodeFileId":81},
    {"id":23,"seriesId":7,"seasonNumber":1,"episodeNumber":3,"title":"Three","episodeFileId":81}
]"#;
const FILES: &[u8] = br#"[{"id":81,"seriesId":7,"seasonNumber":1,"relativePath":"S09E14.mkv"}]"#;

struct Shows {
    pool: PgPool,
    actor: Uuid,
    library: Uuid,
    instance: Uuid,
    dir: TempDir,
    root: Uuid,
    file: Uuid,
    series: String,
}

#[derive(Debug, PartialEq, Eq)]
struct Link {
    item: Uuid,
    series: Uuid,
    season: Uuid,
    edition: Uuid,
    file: Uuid,
}

impl Shows {
    async fn new(pool: PgPool) -> Self {
        let actor = accounts::setup_admin(&pool, "Operator", "fixture".into())
            .await
            .unwrap();
        let library = sqlx::query_scalar(
            "INSERT INTO libraries(name,kind) VALUES ('TV','shows') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("Wave")).unwrap();
        fs::write(dir.path().join(ORIGINAL), MKV).unwrap();
        let path = dir.path().canonicalize().unwrap();
        let remote = path.to_str().unwrap();
        let root = catalog::register_root(&mut pool.acquire().await.unwrap(), library, remote)
            .await
            .unwrap();
        scan_root(&pool, actor, root).await.unwrap();
        let file = sqlx::query_scalar(
            "SELECT id FROM media_files WHERE root_id=$1 AND relative_path=$2 AND available",
        )
        .bind(root)
        .bind(ORIGINAL)
        .fetch_one(&pool)
        .await
        .unwrap();
        let instance = managed::register(&pool, actor, library, Service::Sonarr)
            .await
            .unwrap();
        managed::map_root(&pool, actor, instance, remote, root)
            .await
            .unwrap();
        let series = format!(r#"[{{"id":7,"title":"Wave","path":"{remote}/Wave","tvdbId":1234}}]"#);
        Self {
            pool,
            actor,
            library,
            instance,
            dir,
            root,
            file,
            series,
        }
    }

    async fn import(&self, episodes: &[u8], files: &[u8]) -> Result<Report, managed::Error> {
        managed::sonarr(
            &self.pool,
            self.actor,
            self.instance,
            self.series.as_bytes(),
            episodes,
            files,
        )
        .await
    }

    async fn linked(&self, episodes: &[u8], files: &[u8], linked: usize) {
        assert_eq!(
            self.import(episodes, files).await,
            Ok(Report {
                linked,
                ..Report::default()
            })
        );
        self.check_count(linked).await;
    }

    async fn check_count(&self, episodes: usize) {
        let kinds: Vec<String> =
            sqlx::query_scalar("SELECT kind FROM items WHERE library_id=$1 ORDER BY kind")
                .bind(self.library)
                .fetch_all(&self.pool)
                .await
                .unwrap();
        let mut expected = vec!["episode"; episodes];
        expected.extend(["season", "series"]);
        assert_eq!(kinds, expected);
    }

    async fn link(&self, value: &str, number: i32, title: &str, path: &str) -> Link {
        let item = catalog::find_item(
            &mut self.pool.acquire().await.unwrap(),
            self.library,
            ExternalId {
                source: "sonarr",
                instance: &self.instance.simple().to_string(),
                kind: ItemKind::Episode,
                value,
            },
        )
        .await
        .unwrap()
        .expect("episode linked by Sonarr ID");
        let episode = browse::detail(&self.pool, self.actor, item)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(episode.series_name.as_deref(), Some("Wave"));
        assert_eq!(episode.parent_index_number, Some(1));
        assert_eq!(episode.index_number, Some(number));
        assert_eq!(episode.name, title);
        let choices = catalog::choices(&mut self.pool.acquire().await.unwrap(), self.library, item)
            .await
            .unwrap();
        assert_eq!(choices.len(), 1);
        let choice = &choices[0];
        assert_eq!(choice.root_id, self.root);
        assert_eq!(choice.relative_path, path);
        Link {
            item,
            series: episode.series_id.unwrap(),
            season: episode.season_id.unwrap(),
            edition: choice.edition_id,
            file: choice.file_id,
        }
    }

    async fn pair(&self, path: &str) -> [Link; 2] {
        let two = self.link("22", 2, "Two", path).await;
        let three = self.link("23", 3, "Three", path).await;
        assert_ne!(two.item, three.item);
        assert_ne!(two.edition, three.edition);
        assert_eq!(two.series, three.series);
        assert_eq!(two.season, three.season);
        assert_eq!(two.file, self.file);
        assert_eq!(three.file, self.file);
        [two, three]
    }

    async fn check_state(&self, pair: &[Link; 2]) {
        for (link, played, ticks) in [
            (&pair[0], true, 600_000_000),
            (&pair[1], false, 1_200_000_000),
        ] {
            let data = user_data::get(&self.pool, self.actor, link.item)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(data.played, played);
            assert_eq!(data.position_ticks, ticks);
        }
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t1_repeated_import_links_two_episodes_to_one_misnamed_file(pool: PgPool) {
    let shows = Shows::new(pool).await;
    shows.linked(EPISODES, FILES, 2).await;
    let first = shows.pair(ORIGINAL).await;
    shows.linked(EPISODES, FILES, 2).await;
    assert_eq!(shows.pair(ORIGINAL).await, first);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t2_rename_preserves_each_episodes_identity_position_and_watched_flag(pool: PgPool) {
    let shows = Shows::new(pool).await;
    shows.linked(EPISODES, FILES, 2).await;
    let pair = shows.pair(ORIGINAL).await;
    let session = sessions::authenticate(
        &shows.pool,
        "Operator",
        "fixture".into(),
        Device {
            id: "tv",
            name: "TV",
        },
    )
    .await
    .unwrap()
    .session;
    // Rewatch episode two. Episode three is still on its first play.
    user_data::update(
        &shows.pool,
        shows.actor,
        pair[0].item,
        Update {
            played: Some(true),
            ..Update::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    for (episode, ticks) in [(&pair[0], 600_000_000), (&pair[1], 1_200_000_000)] {
        let play = Playback {
            actor: shows.actor,
            session_id: session.id,
            play_session_id: Uuid::new_v4(),
            item_id: episode.item,
            file_id: episode.file,
        };
        for event in [Event::Start(Some(0)), Event::Stop(Some(ticks))] {
            assert!(progress::report(&shows.pool, play, event).await.unwrap());
        }
    }
    shows.check_state(&pair).await;

    let renamed = "Wave/Combined.mkv";
    fs::rename(
        shows.dir.path().join(ORIGINAL),
        shows.dir.path().join(renamed),
    )
    .unwrap();
    scan_root(&shows.pool, shows.actor, shows.root)
        .await
        .unwrap();
    let files = br#"[{"id":81,"seriesId":7,"seasonNumber":1,"relativePath":"Combined.mkv"}]"#;
    shows.linked(EPISODES, files, 2).await;
    assert_eq!(shows.pair(renamed).await, pair);
    shows.check_state(&pair).await;
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t3_interrupted_list_preserves_links_then_a_full_retry_adds_the_missed_episode_once(
    pool: PgPool,
) {
    let shows = Shows::new(pool).await;
    shows.linked(EPISODES, FILES, 2).await;
    let pair = shows.pair(ORIGINAL).await;
    fs::write(shows.dir.path().join("Wave/Four.mkv"), MKV).unwrap();
    scan_root(&shows.pool, shows.actor, shows.root)
        .await
        .unwrap();
    let files = br#"[
        {"id":81,"seriesId":7,"relativePath":"S09E14.mkv"},
        {"id":82,"seriesId":7,"relativePath":"Four.mkv"}
    ]"#;
    let interrupted = br#"[
        {"id":24,"seriesId":7,"seasonNumber":1,"episodeNumber":4,"title":"Four","episodeFileId":82},
        {"id":22,"seriesId":7,"seasonNumber":1,"episodeNumber":2,"title":"Wrong","episodeFileId":81},"#;
    assert_eq!(
        shows.import(interrupted, files).await,
        Err(managed::Error::Response(SnapshotError::InvalidJson))
    );
    shows.check_count(2).await;
    assert_eq!(shows.pair(ORIGINAL).await, pair);

    let complete = br#"[
        {"id":22,"seriesId":7,"seasonNumber":1,"episodeNumber":2,"title":"Two","episodeFileId":81},
        {"id":23,"seriesId":7,"seasonNumber":1,"episodeNumber":3,"title":"Three","episodeFileId":81},
        {"id":24,"seriesId":7,"seasonNumber":1,"episodeNumber":4,"title":"Four","episodeFileId":82}
    ]"#;
    let mut previous = None;
    for _ in 0..2 {
        shows.linked(complete, files, 3).await;
        assert_eq!(shows.pair(ORIGINAL).await, pair);
        let fourth = shows.link("24", 4, "Four", "Wave/Four.mkv").await;
        assert_eq!(fourth.season, pair[0].season);
        assert_ne!(fourth.file, pair[0].file);
        assert_eq!(previous.get_or_insert(fourth.item), &fourth.item);
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn episode_tvdb_ids_are_scoped_by_sonarr_and_never_rebind_an_episode(pool: PgPool) {
    let shows = Shows::new(pool).await;
    shows.linked(EPISODES, FILES, 2).await;
    let [two, three] = shows.pair(ORIGINAL).await;
    let episodes = br#"[
        {"id":22,"seriesId":7,"seasonNumber":1,"episodeNumber":2,"title":"Two","episodeFileId":81,"tvdbId":0},
        {"id":23,"seriesId":7,"seasonNumber":1,"episodeNumber":3,"title":"Three","episodeFileId":81,"tvdbId":7003}
    ]"#;
    let bindings = || async {
        sqlx::query_as::<_, (Uuid, String, String)>(
            "SELECT item_id,instance,external_id FROM external_ids WHERE source='tvdb' AND kind='episode'"
        ).fetch_all(&shows.pool).await.unwrap()
    };
    let expected = [(
        three.item,
        format!("sonarr:{}", shows.instance.simple()),
        "7003".to_string(),
    )];
    for snapshot in [episodes.as_slice(), episodes, EPISODES] {
        shows.linked(snapshot, FILES, 2).await;
        assert_eq!(bindings().await, expected);
    }
    for conflict in [
        std::str::from_utf8(episodes)
            .unwrap()
            .replace("7003", "7004"),
        std::str::from_utf8(episodes)
            .unwrap()
            .replace("\"tvdbId\":0", "\"tvdbId\":7003"),
    ] {
        let conflict = conflict.replace("Two", "Renamed");
        assert_eq!(
            shows.import(conflict.as_bytes(), FILES).await,
            Err(managed::Error::Conflict)
        );
        assert_eq!(bindings().await, expected);
        let current = shows.pair(ORIGINAL).await;
        assert_eq!((&current[0], &current[1]), (&two, &three));
    }
}
