// SPDX-License-Identifier: AGPL-3.0-or-later

//! SyncPlay membership follows the exact API login and the account's current rights.

use gms_store::{
    accounts, catalog,
    policy::SyncPlayAccess,
    sessions::{self, Device, Session},
    sync_play::{duration_ticks, participants},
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

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn seek_limit_requires_a_visible_source_with_positive_runtime(
    pool: PgPool,
) -> sqlx::Result<()> {
    let (owner, viewer) = setup(&pool).await;
    let file = Uuid::from_u128(1);
    let (library, item) = movie(&pool, "Cinema", file).await?;
    sqlx::query(
        "UPDATE media_files SET fs_device=1,fs_inode=2,byte_length=3,modified_ns=4,
                duration_ns=60000000099 WHERE id=$1",
    )
    .bind(file)
    .execute(&pool)
    .await?;

    assert_eq!(duration_ticks(&pool, viewer.user_id, item).await?, None);
    accounts::set_grant(&pool, owner.user_id, viewer.user_id, library, true)
        .await
        .unwrap();
    let limit = || duration_ticks(&pool, viewer.user_id, item);
    assert_eq!(limit().await?, Some(600_000_000));

    sqlx::query("UPDATE media_files SET available=false WHERE id=$1")
        .bind(file)
        .execute(&pool)
        .await?;
    assert_eq!(limit().await?, None);

    // The chosen cut supplies the limit even when another edition has a known duration.
    let mut db = pool.acquire().await?;
    let edition = catalog::edition(&mut db, item, "Other").await?;
    let other = sqlx::query_scalar(
        "INSERT INTO media_files(library_id, root_id, relative_path, fs_device, fs_inode,
                                 byte_length, modified_ns, duration_ns)
         SELECT library_id, root_id, 'other.mp4', 1, 5, 6, 7, 90000000000
         FROM media_files WHERE id=$1 RETURNING id",
    )
    .bind(file)
    .fetch_one(&mut *db)
    .await?;
    catalog::link_file(&mut db, edition, other).await?;
    drop(db);
    assert_eq!(limit().await?, Some(900_000_000));

    for ns in [None, Some(0_i64), Some(99)] {
        sqlx::query("UPDATE media_files SET available=true,duration_ns=$2 WHERE id=$1")
            .bind(file)
            .bind(ns)
            .execute(&pool)
            .await?;
        assert_eq!(limit().await?, None, "duration in ns: {ns:?}");
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn simultaneous_groups_check_each_device_against_its_own_queue(
    pool: PgPool,
) -> sqlx::Result<()> {
    use gms_store::sync_play::{Audience, audiences};

    let (owner, phone) = setup(&pool).await;
    let tv = login(&pool, "Lee", "tv").await;
    let (library, shared) = movie(&pool, "Shared", Uuid::from_u128(1)).await?;
    let (_, private) = movie(&pool, "Private", Uuid::from_u128(2)).await?;
    accounts::set_grant(&pool, owner.user_id, phone.user_id, library, true)
        .await
        .unwrap();
    let rooms = [
        Audience {
            logins: &[phone.id],
            items: &[shared, shared],
        },
        Audience {
            logins: &[owner.id, tv.id],
            items: &[shared, private],
        },
    ];
    let rows = audiences(&pool, &rooms).await?;
    assert_eq!(rows.len(), 3);
    for login in [phone.id, tv.id, owner.id] {
        let row = rows.iter().find(|r| r.id == login).unwrap();
        assert_eq!(row.queue_allowed, login != tv.id);
    }
    Ok(())
}
