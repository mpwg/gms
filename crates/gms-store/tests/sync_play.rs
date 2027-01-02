// SPDX-License-Identifier: AGPL-3.0-or-later

//! SyncPlay membership follows the exact API login and the account's current rights.

use gms_store::{
    accounts, catalog,
    policy::SyncPlayAccess,
    sessions::{self, Device, Session},
    sync_play::participants,
};
use sqlx::PgPool;
use uuid::Uuid;

async fn login(pool: &PgPool, username: &str, id: &str) -> Session {
    sessions::authenticate(
        pool,
        username,
        "fixture".into(),
        Device { id, name: "Player" },
    )
    .await
    .unwrap()
    .session
}

async fn setup(pool: &PgPool) -> (Session, Session) {
    let owner = accounts::setup_admin(pool, "Owner", "fixture".into())
        .await
        .unwrap();
    accounts::create_user(pool, owner, "Lee", "fixture".into())
        .await
        .unwrap();
    (
        login(pool, "Owner", "tv").await,
        login(pool, "Lee", "phone").await,
    )
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn different_accounts_can_participate_until_permission_is_withdrawn(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (owner, viewer) = setup(&pool).await;
    let logins = [owner.id, viewer.id];
    let rows = participants(&pool, &logins, &[]).await?;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| logins.contains(&row.id)));
    assert!(
        rows.iter()
            .all(|row| row.access == SyncPlayAccess::CreateAndJoinGroups)
    );

    sqlx::query(
        "UPDATE users SET sync_play_access=CASE WHEN id=$1 THEN 'None' ELSE 'JoinGroups' END",
    )
    .bind(owner.user_id)
    .execute(&pool)
    .await?;
    let rows = participants(&pool, &logins, &[]).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, viewer.id);
    assert_eq!(rows[0].user_id, viewer.user_id);
    assert_eq!(rows[0].username, "Lee");
    assert_eq!(rows[0].access, SyncPlayAccess::JoinGroups);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_selected_live_api_logins_count_once_per_device(pool: PgPool) -> sqlx::Result<()> {
    let (tv, disabled) = setup(&pool).await;
    let phone = login(&pool, "Owner", "phone").await;
    let expired = login(&pool, "Owner", "expired").await;
    let revoked = login(&pool, "Owner", "tablet").await;
    let _replacement = login(&pool, "Owner", "tablet").await;
    let browser = sessions::authenticate_admin(&pool, "Owner", "fixture".into(), Uuid::nil())
        .await
        .unwrap()
        .session;
    sqlx::query(
        "UPDATE sessions SET created_at=now()-interval '1 day', expires_at=now() WHERE id=$1",
    )
    .bind(expired.id)
    .execute(&pool)
    .await?;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(disabled.user_id)
        .execute(&pool)
        .await?;

    let logins = [
        tv.id,
        tv.id,
        phone.id,
        expired.id,
        revoked.id,
        browser.id,
        disabled.id,
        Uuid::nil(),
    ];
    let rows = participants(&pool, &logins, &[]).await?;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row.id == tv.id));
    assert!(rows.iter().any(|row| row.id == phone.id));
    assert!(participants(&pool, &[], &[]).await?.is_empty());
    Ok(())
}

async fn movie(pool: &PgPool, name: &str, file: Uuid) -> sqlx::Result<(Uuid, Uuid)> {
    let mut db = pool.acquire().await?;
    let library =
        sqlx::query_scalar("INSERT INTO libraries(name,kind) VALUES ($1,'movies') RETURNING id")
            .bind(name)
            .fetch_one(&mut *db)
            .await?;
    let root = catalog::register_root(&mut db, library, &format!("/{name}")).await?;
    let item = catalog::create_item(&mut db, library, catalog::Item::Movie, name).await?;
    let edition = catalog::edition(&mut db, item, "Main").await?;
    catalog::save_file(&mut db, library, root, file, "movie.mp4").await?;
    catalog::link_file(&mut db, edition, file).await?;
    Ok((library, item))
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn each_login_must_still_see_every_distinct_queued_item(pool: PgPool) -> sqlx::Result<()> {
    let (owner, viewer) = setup(&pool).await;
    let logins = [owner.id, viewer.id];
    let (library, shared) = movie(&pool, "Shared", Uuid::from_u128(1)).await?;
    let file = Uuid::from_u128(2);
    let (other, restricted) = movie(&pool, "Other", file).await?;
    for id in [library, other] {
        accounts::set_grant(&pool, owner.user_id, viewer.user_id, id, true)
            .await
            .unwrap();
    }
    let queue = [shared, restricted, shared];
    assert_eq!(participants(&pool, &logins, &queue).await?.len(), 2);

    accounts::set_grant(&pool, owner.user_id, viewer.user_id, other, false)
        .await
        .unwrap();
    let rows = participants(&pool, &logins, &queue).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, owner.id);
    assert_eq!(
        participants(&pool, &logins, &[shared, shared]).await?.len(),
        2
    );
    assert!(
        participants(&pool, &logins, &[shared, Uuid::nil()])
            .await?
            .is_empty()
    );

    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(file)
        .execute(&pool)
        .await?;
    assert!(participants(&pool, &logins, &queue).await?.is_empty());
    Ok(())
}
