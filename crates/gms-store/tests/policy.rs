// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{AccountError, Role},
    policy::{self, Grants, Update},
};
use sqlx::PgPool;
use uuid::Uuid;

// The HTTP layer is not the only caller. A previously authorized caller must
// lose permission as soon as its current role or enabled state changes.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn policy_writes_recheck_the_current_administrator_in_the_store(
    pool: PgPool,
) -> sqlx::Result<()> {
    let actor: Uuid = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ('Robin','admin',true) RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    let target: Uuid =
        sqlx::query_scalar("INSERT INTO users(username,enabled) VALUES ('Alex',true) RETURNING id")
            .fetch_one(&pool)
            .await?;
    sqlx::query("INSERT INTO libraries(name,kind) VALUES ('Movies','movies')")
        .execute(&pool)
        .await?;
    let changed = || {
        policy::update(
            &pool,
            actor,
            target,
            Update {
                role: Some(Role::Admin),
                enabled: Some(false),
                enable_content_downloading: Some(false),
                enable_video_playback_transcoding: Some(true),
                grants: Some(Grants {
                    all_current: true,
                    ids: Vec::new(),
                }),
            },
        )
    };
    for (role, enabled) in [(Role::Admin, false), (Role::User, true)] {
        sqlx::query("UPDATE users SET role=$2, enabled=$3 WHERE id=$1")
            .bind(actor)
            .bind(role)
            .bind(enabled)
            .execute(&pool)
            .await?;
        assert!(matches!(changed().await, Err(AccountError::Forbidden)));
        let flags: (Role, bool, bool, bool, bool) = sqlx::query_as(
            "SELECT role, enabled, enable_content_downloading, enable_video_playback_transcoding,
                    EXISTS (SELECT FROM library_grants WHERE user_id = $1)
             FROM users WHERE id=$1",
        )
        .bind(target)
        .fetch_one(&pool)
        .await?;
        assert_eq!(flags, (Role::User, true, true, false, false));
    }
    sqlx::query("UPDATE users SET role='admin' WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await?;
    changed().await.unwrap();
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM library_grants WHERE user_id = $1")
        .bind(target)
        .fetch_one(&pool)
        .await?;
    assert_eq!(grants, 1);
    Ok(())
}
