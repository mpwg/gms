// SPDX-License-Identifier: AGPL-3.0-or-later

//! #85. Global policy changes require no worker or manager connections.

use gms_store::{
    accounts::{self, AccountError},
    server_settings::{Settings, load, refresh_minutes, set_refresh, set_video},
};
use sqlx::PgPool;
use uuid::Uuid;

async fn admin(pool: &PgPool, name: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES($1,'admin',true) RETURNING id",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_preserves_the_server_and_defaults_to_periodic_refresh_only(pool: PgPool) {
    sqlx::migrate!().run_to(35, &pool).await.unwrap();
    let actor = admin(&pool, "Operator").await;
    let identity: Uuid = sqlx::query_scalar(
        "UPDATE server_identity SET server_name='Example',remote_access=true RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(gms_store::initialize(&pool).await.unwrap(), identity);
    assert_eq!(
        load(&pool, actor).await.unwrap(),
        Settings {
            allow_video_transcoding: false,
            refresh_minutes: Some(15),
        }
    );
    assert_eq!(refresh_minutes(&pool).await.unwrap(), Some(15));
    let names = sqlx::query_scalar::<_, String>(
        "SELECT server_name FROM server_identity WHERE remote_access",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(names, ["Example"]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn separate_admin_writes_survive_concurrency_and_restart(pool: PgPool) {
    let a = admin(&pool, "Morgan").await;
    let b = admin(&pool, "Robin").await;
    let (video, schedule) =
        tokio::join!(set_video(&pool, a, true), set_refresh(&pool, b, Some(90)));
    video.unwrap();
    schedule.unwrap();
    let options = pool.connect_options().as_ref().clone();
    pool.close().await;
    let reopened = PgPool::connect_with(options).await.unwrap();
    gms_store::initialize(&reopened).await.unwrap();
    assert_eq!(
        load(&reopened, a).await.unwrap(),
        Settings {
            allow_video_transcoding: true,
            refresh_minutes: Some(90),
        }
    );
    set_refresh(&reopened, b, None).await.unwrap();
    assert_eq!(refresh_minutes(&reopened).await.unwrap(), None);
    assert!(load(&reopened, a).await.unwrap().allow_video_transcoding);
    set_video(&reopened, a, false).await.unwrap();
    assert_eq!(
        load(&reopened, b).await.unwrap(),
        Settings {
            allow_video_transcoding: false,
            refresh_minutes: None,
        }
    );
    reopened.close().await;
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn valid_boundaries_reach_the_scheduler_and_invalid_intervals_preserve_them(pool: PgPool) {
    let actor = admin(&pool, "Operator").await;
    for valid in [1, 1440] {
        set_refresh(&pool, actor, Some(valid)).await.unwrap();
        assert_eq!(refresh_minutes(&pool).await.unwrap(), Some(valid));
        for invalid in [0, 1441, u16::MAX] {
            assert!(matches!(
                set_refresh(&pool, actor, Some(invalid)).await,
                Err(AccountError::Invalid)
            ));
            assert_eq!(
                load(&pool, actor).await.unwrap().refresh_minutes,
                Some(valid)
            );
        }
    }
    let error = sqlx::query("UPDATE server_identity SET refresh_minutes=0")
        .execute(&pool)
        .await
        .unwrap_err();
    assert!(error.as_database_error().unwrap().is_check_violation());
    assert_eq!(refresh_minutes(&pool).await.unwrap(), Some(1440));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_enabled_administrators_can_read_or_change_global_policy(pool: PgPool) {
    let actor = admin(&pool, "Operator").await;
    let viewer = accounts::create_pending_user(&pool, actor, "Viewer")
        .await
        .unwrap();
    let disabled = admin(&pool, "Former").await;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(disabled)
        .execute(&pool)
        .await
        .unwrap();
    for denied in [viewer, disabled, Uuid::nil()] {
        assert!(matches!(
            load(&pool, denied).await,
            Err(AccountError::Forbidden)
        ));
        assert!(matches!(
            set_video(&pool, denied, true).await,
            Err(AccountError::Forbidden)
        ));
        assert!(matches!(
            set_refresh(&pool, denied, None).await,
            Err(AccountError::Forbidden)
        ));
    }
    assert_eq!(
        load(&pool, actor).await.unwrap(),
        Settings {
            allow_video_transcoding: false,
            refresh_minutes: Some(15),
        }
    );
}
