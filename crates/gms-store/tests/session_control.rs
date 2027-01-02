// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_store::{
    accounts::{Role, create_user, set_role, setup_admin},
    active_sessions, catalog,
    progress::{self, Event, Playback},
    session_control::{Media, authorize, authorize_media, connected},
    sessions::{Device, Session, SessionError, authenticate, authenticate_admin},
};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

const PASSWORD: &str = "example password";

async fn login(pool: &PgPool, username: &str, id: &str) -> Session {
    authenticate(
        pool,
        username,
        PASSWORD.into(),
        Device { id, name: "Player" },
    )
    .await
    .unwrap()
    .session
}

async fn setup(pool: &PgPool) -> Uuid {
    let owner = setup_admin(pool, "Owner", PASSWORD.into()).await.unwrap();
    create_user(pool, owner, "Viewer", PASSWORD.into())
        .await
        .unwrap();
    owner
}

// Jellyfin 12.4.0 accepted targeted Pause and Seek (204) from another
// login of the same account or an administrator. Unknown IDs returned 404.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn control_accepts_a_second_device_or_an_administrator(pool: PgPool) {
    setup(&pool).await;
    let phone = login(&pool, "Viewer", "phone").await;
    let tv = login(&pool, "Viewer", "tv").await;
    let owner = login(&pool, "Owner", "tablet").await;
    assert!(authorize(&pool, &phone, tv.id).await.unwrap());
    assert!(authorize(&pool, &owner, tv.id).await.unwrap());
    assert!(!authorize(&pool, &phone, Uuid::nil()).await.unwrap());
}

async fn start_playback(pool: &PgPool, session: &Session) -> sqlx::Result<Playback> {
    let mut db = pool.acquire().await?;
    let library = sqlx::query_scalar(
        "WITH library AS (
             INSERT INTO libraries(name,kind) VALUES ('Cinema','movies') RETURNING id
         )
         INSERT INTO library_grants(user_id,library_id) SELECT $1,id FROM library RETURNING library_id",
    )
    .bind(session.user_id)
    .fetch_one(&mut *db)
    .await?;
    let root = catalog::register_root(&mut db, library, "/movies").await?;
    let item_id = catalog::create_item(&mut db, library, catalog::Item::Movie, "Film").await?;
    let edition = catalog::edition(&mut db, item_id, "Cinema").await?;
    let file_id = Uuid::from_u128(11);
    catalog::save_file(&mut db, library, root, file_id, "film.mkv").await?;
    catalog::link_file(&mut db, edition, file_id).await?;
    drop(db);
    let play = Playback {
        actor: session.user_id,
        session_id: session.id,
        play_session_id: Uuid::from_u128(2),
        item_id,
        file_id,
    };
    assert!(progress::report(pool, play, Event::Start(Some(90_000_000))).await?);
    Ok(play)
}

// Jellyfin 12.4.0, POST /Sessions/{id}/Playing/Stop from a different
// regular account returned 403 without a Playstate event on either device.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn forbidden_control_preserves_the_other_accounts_playback(pool: PgPool) -> sqlx::Result<()> {
    let owner = setup(&pool).await;
    create_user(&pool, owner, "Guest", PASSWORD.into())
        .await
        .unwrap();
    let tv = login(&pool, "Viewer", "shared").await;
    let mut guest = login(&pool, "Guest", "shared").await;
    let play = start_playback(&pool, &tv).await?;
    active_sessions::report(&pool, &guest, &json!({"SupportsMediaControl":true}))
        .await
        .unwrap();
    guest.role = Role::Admin;
    assert!(matches!(
        authorize(&pool, &guest, tv.id).await,
        Err(SessionError::Forbidden)
    ));
    let saved: (String, i64, Uuid) =
        sqlx::query_as("SELECT state,position_ticks,session_id FROM playback_sessions WHERE id=$1")
            .bind(play.play_session_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(saved, ("active".into(), 90_000_000, tv.id));
    assert!(progress::ping(&pool, tv.user_id, tv.id, play.play_session_id).await?);
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_role_change_applies_without_a_new_login(pool: PgPool) {
    let owner = setup(&pool).await;
    let actor = login(&pool, "Viewer", "phone").await;
    let target = login(&pool, "Owner", "tv").await;
    assert!(matches!(
        authorize(&pool, &actor, target.id).await,
        Err(SessionError::Forbidden)
    ));
    set_role(&pool, owner, actor.user_id, Role::Admin)
        .await
        .unwrap();
    assert!(authorize(&pool, &actor, target.id).await.unwrap());
}

async fn rejected(pool: &PgPool, actor: &Session, target: Uuid) {
    assert!(matches!(
        authorize(pool, actor, target).await,
        Err(SessionError::Unauthorized)
    ));
    assert!(!connected(pool, actor).await.unwrap());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn callers_and_heartbeats_require_the_exact_session_account_and_device(pool: PgPool) {
    setup(&pool).await;
    let tv = login(&pool, "Viewer", "tv").await;
    let mut actor = login(&pool, "Owner", "tv").await;
    let device = actor.device_id;
    actor.device_id = tv.device_id;
    rejected(&pool, &actor, tv.id).await;
    actor.device_id = device;
    let user = actor.user_id;
    actor.user_id = tv.user_id;
    rejected(&pool, &actor, tv.id).await;
    actor.user_id = user;
    actor.id = Uuid::nil();
    rejected(&pool, &actor, Uuid::nil()).await;
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn reconnecting_the_device_does_not_restore_the_previous_login(pool: PgPool) {
    setup(&pool).await;
    let phone = login(&pool, "Viewer", "phone").await;
    let old = login(&pool, "Viewer", "tv").await;
    assert!(connected(&pool, &old).await.unwrap());
    let replacement = login(&pool, "Viewer", "tv").await;
    rejected(&pool, &old, phone.id).await;
    assert!(!authorize(&pool, &phone, old.id).await.unwrap());
    assert!(authorize(&pool, &phone, replacement.id).await.unwrap());
    assert!(connected(&pool, &replacement).await.unwrap());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn browser_and_inactive_logins_cannot_send_or_receive_commands(
    pool: PgPool,
) -> sqlx::Result<()> {
    setup(&pool).await;
    let owner = login(&pool, "Owner", "phone").await;
    let browser = authenticate_admin(&pool, "Owner", PASSWORD.into(), Uuid::nil())
        .await
        .unwrap();
    let expired = login(&pool, "Viewer", "tv").await;
    sqlx::query(
        "UPDATE sessions SET created_at=now()-interval '1 day', expires_at=now() WHERE id=$1",
    )
    .bind(expired.id)
    .execute(&pool)
    .await?;
    for session in [browser.session, expired] {
        rejected(&pool, &session, owner.id).await;
        assert!(!authorize(&pool, &owner, session.id).await.unwrap());
    }

    let disabled = login(&pool, "Viewer", "tablet").await;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(disabled.user_id)
        .execute(&pool)
        .await?;
    rejected(&pool, &disabled, owner.id).await;
    assert!(!authorize(&pool, &owner, disabled.id).await.unwrap());
    Ok(())
}

// Jellyfin 12.4.0 accepts supported IDs and an empty list. GMS also
// requires every item to remain visible to the receiving account.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn media_commands_recheck_the_receivers_grants_even_for_admins(
    pool: PgPool,
) -> sqlx::Result<()> {
    setup(&pool).await;
    let owner = login(&pool, "Owner", "phone").await;
    let tv = login(&pool, "Viewer", "tv").await;
    let play = start_playback(&pool, &tv).await?;
    let media = Media {
        items: vec![play.item_id, play.item_id],
        source: Some(play.file_id),
    };
    assert!(authorize_media(&pool, &owner, tv.id, &media).await.unwrap());
    assert!(matches!(
        authorize_media(&pool, &tv, owner.id, &media).await,
        Err(SessionError::Forbidden)
    ));
    assert!(
        !authorize_media(&pool, &owner, Uuid::nil(), &media)
            .await
            .unwrap()
    );
    sqlx::query("DELETE FROM library_grants WHERE user_id=$1")
        .bind(tv.user_id)
        .execute(&pool)
        .await?;
    assert!(!authorize_media(&pool, &owner, tv.id, &media).await.unwrap());
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn media_lists_require_every_item_and_a_matching_source(pool: PgPool) -> sqlx::Result<()> {
    setup(&pool).await;
    let tv = login(&pool, "Viewer", "tv").await;
    let phone = login(&pool, "Viewer", "phone").await;
    let play = start_playback(&pool, &tv).await?;
    let unknown = Uuid::nil();
    for (items, source, allowed) in [
        (vec![], None, true),
        (vec![], Some(play.file_id), false),
        (vec![play.item_id], None, true),
        (vec![play.item_id, unknown], Some(play.file_id), false),
        (vec![play.item_id], Some(unknown), false),
    ] {
        let media = Media { items, source };
        assert_eq!(
            authorize_media(&pool, &phone, tv.id, &media).await.unwrap(),
            allowed,
            "{media:?}"
        );
    }

    let media = Media {
        items: vec![unknown],
        source: None,
    };
    login(&pool, "Viewer", "phone").await;
    assert!(matches!(
        authorize_media(&pool, &phone, tv.id, &media).await,
        Err(SessionError::Unauthorized)
    ));
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn display_items_follow_their_available_episodes(pool: PgPool) -> sqlx::Result<()> {
    use catalog::Item;
    setup(&pool).await;
    let tv = login(&pool, "Owner", "tv").await;
    let phone = login(&pool, "Owner", "phone").await;
    let mut db = pool.acquire().await?;
    let library = sqlx::query_scalar(
        "INSERT INTO libraries(name,kind) VALUES ('Shows','shows') RETURNING id",
    )
    .fetch_one(&mut *db)
    .await?;
    let root = catalog::register_root(&mut db, library, "/shows").await?;
    let series_id = catalog::create_item(&mut db, library, Item::Series, "Island").await?;
    let season_id = catalog::create_item(
        &mut db,
        library,
        Item::Season {
            series_id,
            number: 1,
        },
        "Season One",
    )
    .await?;
    let episode = catalog::create_item(
        &mut db,
        library,
        Item::Episode {
            season_id,
            number: 1,
        },
        "Harbor",
    )
    .await?;
    let source = Uuid::from_u128(22);
    let edition = catalog::edition(&mut db, episode, "Broadcast").await?;
    catalog::save_file(&mut db, library, root, source, "episode.mkv").await?;
    catalog::link_file(&mut db, edition, source).await?;
    drop(db);

    let mut media = Media {
        items: vec![series_id, season_id, episode],
        source: Some(source),
    };
    assert!(authorize_media(&pool, &phone, tv.id, &media).await.unwrap());
    media.items = vec![series_id];
    assert!(!authorize_media(&pool, &phone, tv.id, &media).await.unwrap());
    media.source = None;
    assert!(authorize_media(&pool, &phone, tv.id, &media).await.unwrap());
    sqlx::query("UPDATE edition_files SET retired=true WHERE file_id=$1")
        .bind(source)
        .execute(&pool)
        .await?;
    assert!(!authorize_media(&pool, &phone, tv.id, &media).await.unwrap());
    Ok(())
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn an_alternate_cut_cannot_stand_in_for_an_ineligible_source(
    pool: PgPool,
) -> sqlx::Result<()> {
    setup(&pool).await;
    let tv = login(&pool, "Viewer", "tv").await;
    let phone = login(&pool, "Viewer", "phone").await;
    let play = start_playback(&pool, &tv).await?;
    let mut db = pool.acquire().await?;
    let (library, root) = sqlx::query_as("SELECT library_id,root_id FROM media_files WHERE id=$1")
        .bind(play.file_id)
        .fetch_one(&mut *db)
        .await?;
    let file = Uuid::from_u128(12);
    let edition = catalog::edition(&mut db, play.item_id, "Alternate").await?;
    catalog::save_file(&mut db, library, root, file, "alternate.mkv").await?;
    catalog::link_file(&mut db, edition, file).await?;
    drop(db);
    let media = Media {
        items: vec![play.item_id],
        source: Some(file),
    };
    assert!(authorize_media(&pool, &phone, tv.id, &media).await.unwrap());
    for change in [
        "UPDATE media_files SET available=false WHERE id=$1",
        "UPDATE media_files SET available=true, needs_review=true WHERE id=$1",
    ] {
        sqlx::query(change).bind(file).execute(&pool).await?;
        assert!(
            !authorize_media(&pool, &phone, tv.id, &media).await.unwrap(),
            "{change}"
        );
    }
    sqlx::query("UPDATE media_files SET needs_review=false WHERE id=$1")
        .bind(file)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE edition_files SET retired=true WHERE file_id=$1")
        .bind(file)
        .execute(&pool)
        .await?;
    assert!(!authorize_media(&pool, &phone, tv.id, &media).await.unwrap());
    Ok(())
}
