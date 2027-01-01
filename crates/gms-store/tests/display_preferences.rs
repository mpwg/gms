// SPDX-License-Identifier: AGPL-3.0-or-later

//! #96 T2/T3. A client replaces one account's display settings at a time.

use gms_store::display_preferences::{Preferences, load, save};
use sqlx::PgPool;
use uuid::Uuid;

async fn user(pool: &PgPool, name: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO users(username, enabled) VALUES ($1, true) RETURNING id")
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn grid() -> Preferences {
    Preferences {
        sort_by: "SortName".into(),
        descending: false,
        remember_indexing: true,
        remember_sorting: false,
        vertical: true,
        show_sidebar: false,
        show_backdrop: true,
        custom: [
            ("layout".into(), Some("grid".into())),
            ("theme".into(), None),
        ]
        .into(),
    }
}

fn list() -> Preferences {
    Preferences {
        sort_by: "DateCreated".into(),
        descending: true,
        remember_indexing: false,
        remember_sorting: true,
        vertical: false,
        show_sidebar: true,
        show_backdrop: false,
        custom: [("layout".into(), Some("list".into()))].into(),
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn account_client_case_and_preference_id_isolate_updates(pool: PgPool) {
    let a = user(&pool, "Robin").await;
    let b = user(&pool, "Alex").await;
    let id = Uuid::from_u128(1);
    let other = Uuid::from_u128(2);
    let keys = [
        (a, "Web", id),
        (a, "web", id),
        (a, "Web", other),
        (b, "Web", id),
    ];
    for (actor, client, key) in keys {
        assert_eq!(load(&pool, actor, client, key).await.unwrap(), None);
        assert!(save(&pool, actor, client, key, &grid()).await.unwrap());
    }
    assert!(save(&pool, a, "Web", id, &list()).await.unwrap());
    assert_eq!(load(&pool, a, "Web", id).await.unwrap(), Some(list()));
    for (actor, client, key) in keys.into_iter().skip(1) {
        assert_eq!(load(&pool, actor, client, key).await.unwrap(), Some(grid()));
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn disabled_accounts_cannot_read_or_overwrite_and_deletion_clears_settings(pool: PgPool) {
    let actor = user(&pool, "Robin").await;
    let id = Uuid::from_u128(1);
    assert!(save(&pool, actor, "Web", id, &grid()).await.unwrap());
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    for denied in [actor, Uuid::nil()] {
        assert_eq!(load(&pool, denied, "Web", id).await.unwrap(), None);
        assert!(!save(&pool, denied, "Web", id, &list()).await.unwrap());
    }
    sqlx::query("UPDATE users SET enabled=true WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(load(&pool, actor, "Web", id).await.unwrap(), Some(grid()));
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO users(id, username, enabled) VALUES ($1, 'Robin', true)")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(load(&pool, actor, "Web", id).await.unwrap(), None);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn invalid_keys_and_malformed_custom_values_never_replace_valid_settings(pool: PgPool) {
    let actor = user(&pool, "Robin").await;
    let id = Uuid::from_u128(1);
    for bad in ["", "  ", "\u{2003}", "TV\n", &"é".repeat(257)] {
        assert!(save(&pool, actor, bad, id, &grid()).await.is_err());
        assert!(load(&pool, actor, bad, id).await.is_err());
    }
    let client = "é".repeat(256);
    assert!(save(&pool, actor, &client, id, &grid()).await.unwrap());
    for bad in [
        "",
        "{",
        "null",
        "[]",
        "false",
        r#""text""#,
        r#"{"layout": 17}"#,
    ] {
        // Bypass the typed API to verify PostgreSQL rejects unreadable records.
        let result = sqlx::query(
            "UPDATE display_preferences SET settings=jsonb_set(settings, '{custom}', $2::text::jsonb)
             WHERE user_id=$1",
        )
        .bind(actor)
        .bind(bad)
        .execute(&pool)
        .await;
        let error = result.unwrap_err();
        let code = error.as_database_error().unwrap().code().unwrap();
        assert_eq!(
            code,
            if matches!(bad, "" | "{") {
                "22P02"
            } else {
                "23514"
            }
        );
        assert_eq!(load(&pool, actor, &client, id).await.unwrap(), Some(grid()));
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn concurrent_writes_publish_one_complete_version(pool: PgPool) {
    let actor = user(&pool, "Robin").await;
    let id = Uuid::from_u128(1);
    let a = grid();
    let b = list();
    for _ in 0..2 {
        let (first, second) = tokio::join!(
            save(&pool, actor, "Web", id, &a),
            save(&pool, actor, "Web", id, &b),
        );
        assert!(first.unwrap() && second.unwrap());
        let stored = load(&pool, actor, "Web", id).await.unwrap().unwrap();
        assert!(stored == a || stored == b);
    }
}
