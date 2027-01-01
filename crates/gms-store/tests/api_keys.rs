// SPDX-License-Identifier: AGPL-3.0-or-later

//! #102. Jellyfin 12.4.0 /Auth/Keys with synthetic accounts returned ordered
//! entries with an app, a 32-character token and two UTC timestamps. GMS
//! additionally isolates API keys from user sessions and encrypts the tokens.

use gms_store::{
    api_keys::{Error, MasterKey, authenticate, create, list, revoke},
    sessions::{self, SessionError},
};
use sqlx::PgPool;
use uuid::Uuid;

async fn admin(pool: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ('Operator','admin',true) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn admin_can_recover_and_revoke_distinct_keys_for_the_same_app(pool: PgPool) {
    let actor = admin(&pool).await;
    let master = MasterKey::new([7; 32]);
    for _ in 0..2 {
        create(&pool, actor, &master, "Catalog").await.unwrap();
    }
    let keys = list(&pool, actor, &master).await.unwrap();
    assert_eq!(keys.len(), 2);
    assert!(keys[0].id > 0 && keys[0].id < keys[1].id);
    assert!(keys[0].token != keys[1].token);
    for key in &keys {
        assert_eq!(key.app, "Catalog");
        assert_eq!(key.token.len(), 32);
        assert!(
            key.token
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        );
        for date in [&key.created, &key.last_activity] {
            assert!(date.contains('T') && date.ends_with('Z'));
        }
        assert!(key.last_activity >= key.created);
    }
    let restarted = MasterKey::new([7; 32]);
    let again = list(&pool, actor, &restarted).await.unwrap();
    assert_eq!(again.len(), keys.len());
    for (before, after) in keys.iter().zip(again) {
        assert_eq!(before.id, after.id);
        assert!(before.token == after.token);
        assert_eq!(before.created, after.created);
        assert_eq!(before.last_activity, after.last_activity);
        assert_eq!(
            gms_store::api_keys::authenticated_id(&pool, &restarted, &after.token)
                .await
                .unwrap(),
            Some(after.id)
        );
    }
    for token in ["unknown", &keys[0].token, &keys[0].token] {
        revoke(&pool, actor, token).await.unwrap();
    }
    let remaining = list(&pool, actor, &master).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, keys[1].id);
    assert!(!authenticate(&pool, &master, &keys[0].token).await.unwrap());
    assert!(authenticate(&pool, &master, &keys[1].token).await.unwrap());
    assert!(matches!(
        sessions::resolve(&pool, &keys[1].token, None).await,
        Err(SessionError::Unauthorized)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn every_credential_operation_requires_a_current_enabled_admin(pool: PgPool) {
    let operator = admin(&pool).await;
    let master = MasterKey::new([1; 32]);
    let users: Vec<Uuid> = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES
         ('Viewer','user',true),('Disabled','admin',false) RETURNING id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for actor in users.into_iter().chain([Uuid::new_v4()]) {
        assert_eq!(
            create(&pool, actor, &master, "").await,
            Err(Error::Forbidden)
        );
        assert!(matches!(
            list(&pool, actor, &master).await,
            Err(Error::Forbidden)
        ));
        assert_eq!(revoke(&pool, actor, "missing").await, Err(Error::Forbidden));
    }
    create(&pool, operator, &master, "Bridge").await.unwrap();
    let keys = list(&pool, operator, &master).await.unwrap();
    sqlx::query("UPDATE users SET role='user' WHERE id=$1")
        .bind(operator)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        create(&pool, operator, &master, "Bridge").await,
        Err(Error::Forbidden)
    );
    assert!(matches!(
        list(&pool, operator, &master).await,
        Err(Error::Forbidden)
    ));
    assert_eq!(
        revoke(&pool, operator, &keys[0].token).await,
        Err(Error::Forbidden)
    );
    assert!(authenticate(&pool, &master, &keys[0].token).await.unwrap());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_app_names_leave_no_rows(pool: PgPool) {
    let actor = admin(&pool).await;
    let master = MasterKey::new([1; 32]);
    for app in ["", "  ", "a\0b", "a\nb", &"ä".repeat(257)] {
        assert_eq!(
            create(&pool, actor, &master, app).await,
            Err(Error::Invalid)
        );
    }
    assert!(list(&pool, actor, &master).await.unwrap().is_empty());
    let name = "ä".repeat(256);
    create(&pool, actor, &master, &name).await.unwrap();
    assert_eq!(list(&pool, actor, &master).await.unwrap()[0].app, name);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn database_keeps_only_a_digest_nonce_and_authenticated_ciphertext(pool: PgPool) {
    let actor = admin(&pool).await;
    let master = MasterKey::new([3; 32]);
    for app in ["Bridge", "Library"] {
        create(&pool, actor, &master, app).await.unwrap();
    }
    let keys = list(&pool, actor, &master).await.unwrap();
    let mut previous_nonce = None;
    for key in keys {
        let (digest, nonce, ciphertext, row): (Vec<u8>, Vec<u8>, Vec<u8>, String) = sqlx::query_as(
            "SELECT token_digest, nonce, ciphertext, to_jsonb(k)::text FROM api_keys k WHERE id=$1",
        )
        .bind(key.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(digest == gms_auth::token_digest(&key.token));
        assert!(!row.contains(&key.token));
        assert_eq!(nonce.len(), 24);
        assert_eq!(ciphertext.len(), 48);
        assert!(
            !ciphertext
                .windows(32)
                .any(|bytes| bytes == key.token.as_bytes())
        );
        assert!(previous_nonce.as_ref() != Some(&nonce));
        previous_nonce = Some(nonce);
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_a_verified_token_changes_activity_without_creating_a_session(pool: PgPool) {
    let actor = admin(&pool).await;
    let master = MasterKey::new([2; 32]);
    create(&pool, actor, &master, "Bridge").await.unwrap();
    sqlx::query("UPDATE api_keys SET created_at='2001-02-03 04:05:06+00', last_activity='2001-02-03 04:05:06+00'")
        .execute(&pool).await.unwrap();
    let keys = list(&pool, actor, &master).await.unwrap();
    let key = &keys[0];
    assert_eq!(key.created, "2001-02-03T04:05:06.000000Z");
    for token in ["", "wrong", &"0".repeat(32), &"f".repeat(64)] {
        assert!(!authenticate(&pool, &master, token).await.unwrap());
    }
    let wrong = MasterKey::new([4; 32]);
    assert_eq!(
        authenticate(&pool, &wrong, &key.token).await,
        Err(Error::Unavailable)
    );
    assert!(matches!(
        list(&pool, actor, &wrong).await,
        Err(Error::Unavailable)
    ));
    assert_eq!(
        list(&pool, actor, &master).await.unwrap()[0].last_activity,
        key.last_activity
    );
    assert!(authenticate(&pool, &master, &key.token).await.unwrap());
    let updated = list(&pool, actor, &master).await.unwrap();
    assert!(updated[0].last_activity > key.last_activity);
    assert_eq!(updated[0].created, key.created);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn conflicting_master_keys_cannot_initialize_one_key_list(pool: PgPool) {
    let operator = admin(&pool).await;
    let other: Uuid = sqlx::query_scalar(
        "INSERT INTO users(username,role,enabled) VALUES ('Second','admin',true) RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let a = MasterKey::new([1; 32]);
    let b = MasterKey::new([2; 32]);
    let attempts = tokio::join!(
        create(&pool, operator, &a, "First"),
        create(&pool, other, &b, "Second"),
    );
    let (active, rejected) = match attempts {
        (Ok(()), Err(Error::Unavailable)) => (&a, &b),
        (Err(Error::Unavailable), Ok(())) => (&b, &a),
        _ => panic!("exactly one master can initialize the list"),
    };
    assert_eq!(
        create(&pool, operator, rejected, "Retry").await,
        Err(Error::Unavailable)
    );
    let rows = list(&pool, other, active).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(authenticate(&pool, active, &rows[0].token).await.unwrap());
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn altered_records_cannot_be_listed_or_used(pool: PgPool) {
    let actor = admin(&pool).await;
    let master = MasterKey::new([3; 32]);
    for sql in [
        "UPDATE api_keys SET app='Other'",
        "UPDATE api_keys SET id=id+100",
        "UPDATE api_keys SET nonce=set_byte(nonce,0,get_byte(nonce,0) # 1)",
        "UPDATE api_keys SET ciphertext=set_byte(ciphertext,47,get_byte(ciphertext,47) # 1)",
    ] {
        create(&pool, actor, &master, "Catalog").await.unwrap();
        let rows = list(&pool, actor, &master).await.unwrap();
        sqlx::query(sql).execute(&pool).await.unwrap();
        assert!(matches!(
            list(&pool, actor, &master).await,
            Err(Error::Unavailable)
        ));
        assert_eq!(
            authenticate(&pool, &master, &rows[0].token).await,
            Err(Error::Unavailable)
        );
        let unchanged: bool = sqlx::query_scalar("SELECT last_activity = created_at FROM api_keys")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(unchanged);
        revoke(&pool, actor, &rows[0].token).await.unwrap();
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn replacing_a_lookup_digest_cannot_authorize_another_token(pool: PgPool) {
    let actor = admin(&pool).await;
    let master = MasterKey::new([4; 32]);
    create(&pool, actor, &master, "Bridge").await.unwrap();
    let other = "a".repeat(32);
    sqlx::query("UPDATE api_keys SET token_digest=$1")
        .bind(gms_auth::token_digest(&other).as_slice())
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        list(&pool, actor, &master).await,
        Err(Error::Unavailable)
    ));
    assert_eq!(
        authenticate(&pool, &master, &other).await,
        Err(Error::Unavailable)
    );
}
