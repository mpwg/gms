// SPDX-License-Identifier: AGPL-3.0-or-later

mod legacy_login;

use gms_store::{
    accounts::{AccountError, Role, create_user, set_role, setup_admin},
    policy::{self, Grants, Update},
    sessions::{
        Device, SessionError, authenticate, authenticate_admin, logout, logout_admin, resolve,
        resolve_admin, revoke,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

const PASSWORD: &str = "sample password";

async fn setup(pool: &PgPool) -> Uuid {
    setup_admin(pool, "Admin", PASSWORD.into()).await.unwrap()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn upgrade_keeps_existing_api_sessions_out_of_the_browser_channel(pool: PgPool) {
    let migrations = sqlx::migrate!();
    migrations.run_to(33, &pool).await.unwrap();
    let owner = setup(&pool).await;
    let library = sqlx::query_scalar(
        "WITH library AS (
             INSERT INTO libraries(name, kind) VALUES ('Cinema', 'movies') RETURNING id
         )
         INSERT INTO library_grants(user_id, library_id)
         SELECT $1, id FROM library RETURNING library_id",
    )
    .bind(owner)
    .fetch_one(&pool)
    .await
    .unwrap();
    let id = format!("gms-admin-{}", Uuid::new_v4());
    let api = legacy_login::insert(&pool, owner, &id, "GMS Administration").await;
    let player = legacy_login::insert(&pool, owner, "tv", "Screen").await;

    migrations.run(&pool).await.unwrap();
    for login in [api, player] {
        login.assert_upgraded(&pool, &[library]).await;
        unauthorized(resolve_admin(&pool, &login.token).await);
    }
}

#[track_caller]
fn unauthorized<T>(result: Result<T, SessionError>) {
    assert!(matches!(result, Err(SessionError::Unauthorized)));
}

// #91. A client can supply the same external ID as a GMS administration browser.
#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn browser_and_api_logins_replace_only_their_own_channel(pool: PgPool) {
    setup(&pool).await;
    let id = Uuid::new_v4();
    let external = format!("gms-admin-{id}");
    let browser = || authenticate_admin(&pool, "Admin", PASSWORD.into(), id);
    let api = |name| {
        authenticate(
            &pool,
            "Admin",
            PASSWORD.into(),
            Device {
                id: &external,
                name,
            },
        )
    };

    let first_browser = browser().await.unwrap();
    let first_api = api("Player").await.unwrap();
    let kept = resolve_admin(&pool, &first_browser.token)
        .await
        .expect("API login must leave the browser signed in");
    assert_eq!(kept.id, first_browser.session.id);
    assert_eq!(kept.device_name, "GMS Administration");

    let next_api = api("Den").await.unwrap();
    unauthorized(resolve(&pool, &first_api.token, Some(&external)).await);
    let kept = resolve_admin(&pool, &first_browser.token)
        .await
        .expect("API replacement must leave the browser signed in");
    assert_eq!(kept.device_name, "GMS Administration");

    let next_browser = browser().await.unwrap();
    unauthorized(resolve_admin(&pool, &first_browser.token).await);
    let kept = resolve(&pool, &next_api.token, Some(&external))
        .await
        .expect("browser replacement must leave the API client signed in");
    assert_eq!(kept.id, next_api.session.id);
    assert_eq!(kept.device_name, "Den");
    let listed = gms_store::devices::list(&pool, &kept, None, Some(&external))
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "Den");
    let current = resolve_admin(&pool, &next_browser.token).await.unwrap();
    assert_eq!(current.device_name, "GMS Administration");
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn browser_and_api_tokens_are_distinct_even_with_an_admin_device_label(pool: PgPool) {
    let owner = setup(&pool).await;
    let id = Uuid::new_v4();
    let external = format!("gms-admin-{id}");
    let device = Device {
        id: &external,
        name: "GMS Administration",
    };
    let api = authenticate(&pool, "Admin", PASSWORD.into(), device)
        .await
        .unwrap();
    unauthorized(resolve_admin(&pool, &api.token).await);
    unauthorized(logout_admin(&pool, &api.token).await);
    assert!(resolve(&pool, &api.token, None).await.is_ok());
    let api_lifetime: bool = sqlx::query_scalar(
        "SELECT expires_at = created_at + interval '30 days' FROM sessions WHERE id=$1",
    )
    .bind(api.session.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(api_lifetime);

    let browser = authenticate_admin(&pool, " ADMIN ", PASSWORD.into(), id)
        .await
        .unwrap();
    let login = resolve_admin(&pool, &browser.token).await.unwrap();
    assert_eq!(login.id, browser.session.id);
    assert_eq!(login.user_id, owner);
    assert_eq!(login.role, Role::Admin);
    assert_eq!(login.external_id, external);
    assert_eq!(login.device_name, "GMS Administration");
    let (short, separated): (bool, bool) = sqlx::query_as(
        "SELECT expires_at = created_at + interval '8 hours', token_digest <> $2
         FROM sessions WHERE id=$1",
    )
    .bind(login.id)
    .bind(gms_auth::token_digest(&browser.token).as_slice())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(short && separated);
    for supplied_id in [None, Some(external.as_str())] {
        unauthorized(resolve(&pool, &browser.token, supplied_id).await);
        unauthorized(logout(&pool, &browser.token, supplied_id).await);
    }
    logout_admin(&pool, &browser.token).await.unwrap();
    unauthorized(resolve_admin(&pool, &browser.token).await);
    unauthorized(logout_admin(&pool, &browser.token).await);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn rejected_logins_neither_register_devices_nor_replace_existing_sessions(pool: PgPool) {
    let owner = setup(&pool).await;
    create_user(&pool, owner, "Viewer", PASSWORD.into())
        .await
        .unwrap();
    let id = Uuid::new_v4();
    let label = format!("gms-admin-{id}");
    let device = Device {
        id: &label,
        name: "TV",
    };
    let api = authenticate(&pool, "Viewer", PASSWORD.into(), device)
        .await
        .unwrap();
    assert!(matches!(
        authenticate_admin(&pool, "Viewer", PASSWORD.into(), id).await,
        Err(SessionError::Forbidden)
    ));
    let session = resolve(&pool, &api.token, None).await.unwrap();
    assert_eq!(session.id, api.session.id);
    assert_eq!(session.device_name, "TV");

    let active = authenticate_admin(&pool, "Admin", PASSWORD.into(), id)
        .await
        .unwrap();
    unauthorized(authenticate_admin(&pool, "Admin", "wrong".into(), id).await);
    assert_eq!(
        resolve_admin(&pool, &active.token).await.unwrap().id,
        active.session.id
    );
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        authenticate_admin(&pool, "Admin", PASSWORD.into(), id).await,
        Err(SessionError::Forbidden)
    ));
    for name in ["Admin", "Viewer", "missing"] {
        unauthorized(authenticate_admin(&pool, name, "wrong".into(), id).await);
    }
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM devices), count(*), count(revoked_at) FROM sessions",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (2, 2, 0));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn administrator_access_must_still_be_current_when_resolving(pool: PgPool) {
    let owner = setup(&pool).await;
    let other = create_user(&pool, owner, "Other", PASSWORD.into())
        .await
        .unwrap();
    set_role(&pool, owner, other, Role::Admin).await.unwrap();
    let login = authenticate_admin(&pool, "Other", PASSWORD.into(), Uuid::new_v4())
        .await
        .unwrap();
    resolve_admin(&pool, &login.token).await.unwrap();
    set_role(&pool, owner, other, Role::User).await.unwrap();
    unauthorized(resolve_admin(&pool, &login.token).await);
    set_role(&pool, owner, other, Role::Admin).await.unwrap();
    unauthorized(resolve_admin(&pool, &login.token).await);

    let login = authenticate_admin(&pool, "Admin", PASSWORD.into(), Uuid::new_v4())
        .await
        .unwrap();
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    unauthorized(resolve_admin(&pool, &login.token).await);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn committed_demotion_ends_all_browser_sessions_but_preserves_the_api(pool: PgPool) {
    let owner = setup(&pool).await;
    let user = create_user(&pool, owner, "Other", PASSWORD.into())
        .await
        .unwrap();
    set_role(&pool, owner, user, Role::Admin).await.unwrap();
    let browser = || authenticate_admin(&pool, "Other", PASSWORD.into(), Uuid::new_v4());
    let first = browser().await.unwrap();
    let second = browser().await.unwrap();
    let label = format!("gms-admin-{}", Uuid::new_v4());
    let device = Device {
        id: &label,
        name: "GMS Administration",
    };
    let api = authenticate(&pool, "Other", PASSWORD.into(), device)
        .await
        .unwrap();

    let update = |role, grants| {
        policy::update(
            &pool,
            owner,
            user,
            Update {
                role: Some(role),
                grants,
                ..Default::default()
            },
        )
    };
    update(Role::Admin, Some(Grants::default())).await.unwrap();
    resolve_admin(&pool, &first.token).await.unwrap();
    let stale = Grants {
        ids: vec![Uuid::new_v4()],
        ..Default::default()
    };
    assert!(matches!(
        update(Role::User, Some(stale)).await,
        Err(AccountError::Invalid)
    ));
    resolve_admin(&pool, &second.token).await.unwrap();

    update(Role::User, None).await.unwrap();
    assert_eq!(
        resolve(&pool, &api.token, None).await.unwrap().role,
        Role::User
    );
    update(Role::Admin, None).await.unwrap();
    unauthorized(resolve_admin(&pool, &first.token).await);
    unauthorized(resolve_admin(&pool, &second.token).await);
    assert_eq!(
        resolve(&pool, &api.token, None).await.unwrap().id,
        api.session.id
    );
    let fresh = browser().await.unwrap();
    resolve_admin(&pool, &fresh.token).await.unwrap();
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_browser_session_ends_on_replacement_revocation_or_expiration(pool: PgPool) {
    let owner = setup(&pool).await;
    let id = Uuid::new_v4();
    let first = authenticate_admin(&pool, "Admin", PASSWORD.into(), id)
        .await
        .unwrap();
    let second = authenticate_admin(&pool, "Admin", PASSWORD.into(), id)
        .await
        .unwrap();
    unauthorized(resolve_admin(&pool, &first.token).await);
    revoke(&pool, owner, second.session.id).await.unwrap();
    unauthorized(resolve_admin(&pool, &second.token).await);
    let third = authenticate_admin(&pool, "Admin", PASSWORD.into(), id)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE sessions SET created_at=created_at-interval '9 hours',
                             expires_at=expires_at-interval '9 hours' WHERE id=$1",
    )
    .bind(third.session.id)
    .execute(&pool)
    .await
    .unwrap();
    unauthorized(resolve_admin(&pool, &third.token).await);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_demotion_while_login_is_pending_prevents_issuing_a_cookie(pool: PgPool) {
    let owner = setup(&pool).await;
    let user = create_user(&pool, owner, "Other", PASSWORD.into())
        .await
        .unwrap();
    set_role(&pool, owner, user, Role::Admin).await.unwrap();
    let mut demotion = pool.begin().await.unwrap();
    sqlx::query("UPDATE users SET role='user' WHERE id=$1")
        .bind(user)
        .execute(&mut *demotion)
        .await
        .unwrap();

    // Let the login verify the password, then commit when it reaches the account lock.
    let waiting = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
             AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
        )
        .fetch_one(&mut *demotion)
        .await
        .unwrap()
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    let mut attempt = std::pin::pin!(authenticate_admin(
        &pool,
        "Other",
        PASSWORD.into(),
        Uuid::new_v4()
    ));
    tokio::select! {
        _ = &mut attempt => panic!("login completed before the pending role change"),
        () = waiting => (),
        () = tokio::time::sleep(std::time::Duration::from_secs(30)) => panic!("login never reached the account lock"),
    }
    demotion.commit().await.unwrap();
    assert!(matches!(attempt.await, Err(SessionError::Forbidden)));
    let added: bool = sqlx::query_scalar("SELECT EXISTS (SELECT FROM devices)")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!added);
}
