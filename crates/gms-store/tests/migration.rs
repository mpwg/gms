// SPDX-License-Identifier: AGPL-3.0-or-later

//! #84. Simulated importer input only, with no external service or worker.

use gms_store::{
    accounts,
    migration::{self, Entry, Error, Outcome, Reason, Section, Source, State},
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

fn label(id: u128, name: &str) -> Source {
    Source {
        id: Uuid::from_u128(id),
        name: name.into(),
    }
}

fn confirmed(id: u128) -> Entry {
    Entry {
        object: label(id, "Film"),
        target: Some(label(id + 100, "Film")),
        outcome: Outcome::Confirmed,
        reason: Reason::Matched,
    }
}

fn section() -> Section {
    Section {
        account: label(1, "Robin"),
        library: label(2, "Cinema"),
        category: "History".into(),
        available: Some(1),
        inaccessible: Some(0),
        entries: vec![confirmed(10)],
    }
}

fn mixed() -> Section {
    Section {
        available: Some(2),
        inaccessible: Some(1),
        entries: vec![
            confirmed(10),
            Entry {
                object: label(11, "Guest"),
                target: None,
                outcome: Outcome::Skipped,
                reason: Reason::Guest,
            },
            Entry {
                object: label(12, "Private"),
                target: None,
                outcome: Outcome::Inaccessible,
                reason: Reason::AccessDenied,
            },
        ],
        ..section()
    }
}

async fn queued(pool: &PgPool) -> (Uuid, Uuid, Uuid) {
    let actor = admin(pool, "Operator").await;
    let source = migration::register(pool, actor, "Synthetic").await.unwrap();
    let run = migration::start(pool, actor, source).await.unwrap();
    (actor, source, run)
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t1_distinct_sources_and_groups_keep_same_names_and_unknown_counts(pool: PgPool) {
    let (a, source, run) = queued(&pool).await;
    let other = migration::register(&pool, a, "Synthetic").await.unwrap();
    let sources = migration::sources(&pool, a).await.unwrap();
    assert_eq!(sources.len(), 2);
    assert_ne!(source, other);
    assert!(sources.iter().all(|s| s.name == "Synthetic"));
    assert!(migration::report(&pool, a, other).await.unwrap().is_none());
    let mut group = mixed();
    group.available = Some(3);
    group.entries.push(Entry {
        object: label(13, "Remake"),
        target: Some(label(17, "Candidate")),
        outcome: Outcome::Conflict,
        reason: Reason::Ambiguous,
    });
    let empty = Section {
        account: label(3, "Robin"),
        available: Some(0),
        entries: vec![],
        ..section()
    };
    let unknown = Section {
        library: label(4, "Cinema"),
        available: None,
        inaccessible: None,
        entries: vec![],
        ..section()
    };
    let different = Section {
        category: "Favorites".into(),
        ..section()
    };
    migration::publish(
        &pool,
        a,
        source,
        run,
        &[group.clone(), empty, unknown, different],
    )
    .await
    .unwrap();
    let report = migration::report(&pool, a, source).await.unwrap().unwrap();
    assert_eq!(report.id, run);
    assert_eq!(report.state, State::Blocked);
    assert_eq!(report.groups.len(), 4);
    let g = report
        .groups
        .iter()
        .find(|g| {
            g.account == group.account && g.library == group.library && g.category == "History"
        })
        .unwrap();
    assert_eq!(
        (
            g.available,
            g.confirmed,
            g.skipped,
            g.inaccessible,
            g.conflicts
        ),
        (Some(3), 1, 1, Some(1), 1)
    );
    let empty = report
        .groups
        .iter()
        .find(|g| g.account.id == Uuid::from_u128(3))
        .unwrap();
    assert_eq!((empty.available, empty.inaccessible), (Some(0), Some(0)));
    let unknown = report
        .groups
        .iter()
        .find(|g| g.library.id == Uuid::from_u128(4))
        .unwrap();
    assert_eq!((unknown.available, unknown.inaccessible), (None, None));
    let page = migration::details(&pool, a, source, run, g.id, 0)
        .await
        .unwrap();
    assert_eq!(page.total, 4);
    assert_eq!(page.items, group.entries);
    assert_eq!(page.items[2].reason.to_string(), "Access denied");
    assert_eq!(page.items[3].reason.to_string(), "Ambiguous match");
    assert_eq!(page.items[0].outcome.to_string(), "Confirmed");
    assert!(
        migration::details(&pool, a, other, run, g.id, 0)
            .await
            .is_err()
    );
    assert_eq!(
        migration::finalize(&pool, a, source, run).await,
        Err(Error::Blocked)
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t2_replaced_reports_reject_old_confirmations_details_and_late_results(pool: PgPool) {
    let (a, source, old) = queued(&pool).await;
    assert_eq!(
        migration::finalize(&pool, a, source, old).await,
        Err(Error::Blocked)
    );
    migration::publish(&pool, a, source, old, &[section()])
        .await
        .unwrap();
    let ready = migration::report(&pool, a, source).await.unwrap().unwrap();
    assert_eq!(ready.state, State::Ready);
    assert_eq!(
        migration::publish(&pool, a, source, old, &[mixed()]).await,
        Err(Error::Blocked)
    );
    assert_eq!(
        migration::report(&pool, a, source).await.unwrap(),
        Some(ready)
    );
    let current = migration::start(&pool, a, source).await.unwrap();
    assert_ne!(current, old);
    let pending = migration::report(&pool, a, source).await.unwrap().unwrap();
    assert_eq!((pending.id, pending.state), (current, State::Queued));
    assert!(pending.groups.is_empty() && pending.final_job.is_none());
    assert_eq!(
        migration::publish(&pool, a, source, old, &[section()]).await,
        Err(Error::Stale)
    );
    assert_eq!(
        migration::finalize(&pool, a, source, old).await,
        Err(Error::Stale)
    );
    migration::publish(&pool, a, source, current, &[section()])
        .await
        .unwrap();
    assert_eq!(
        migration::finalize(&pool, a, source, old).await,
        Err(Error::Stale)
    );
    let active = migration::report(&pool, a, source).await.unwrap().unwrap();
    assert!(active.final_job.is_none());
    assert!(matches!(
        migration::details(&pool, a, source, old, active.groups[0].id, 0).await,
        Err(Error::Stale)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn t3_concurrent_approvals_and_a_restart_keep_one_pending_job(pool: PgPool) {
    let (a, source, run) = queued(&pool).await;
    let b = admin(&pool, "Second").await;
    migration::publish(&pool, a, source, run, &[mixed()])
        .await
        .unwrap();
    let ready = migration::report(&pool, a, source).await.unwrap().unwrap();
    assert_eq!(ready.state, State::Ready);
    let (first, second) = tokio::join!(
        migration::finalize(&pool, a, source, run),
        migration::finalize(&pool, b, source, run)
    );
    let job = first.unwrap();
    assert_eq!(second, Ok(job));
    assert_ne!(job, run);
    let options = pool.connect_options().as_ref().clone();
    pool.close().await;
    let reopened = PgPool::connect_with(options).await.unwrap();
    gms_store::initialize(&reopened).await.unwrap();
    assert_eq!(
        migration::finalize(&reopened, a, source, run).await,
        Ok(job)
    );
    let pending = migration::report(&reopened, b, source)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.groups, ready.groups);
    assert_eq!(
        (pending.state, pending.final_job),
        (State::FinalQueued, Some(job))
    );
    assert_eq!(
        migration::start(&reopened, a, source).await,
        Err(Error::Blocked)
    );
    let rows = sqlx::query_as::<_, (Uuid, Uuid)>("SELECT id,run_id FROM migration_final_jobs")
        .fetch_all(&reopened)
        .await
        .unwrap();
    assert_eq!(rows, [(job, run)]);
    reopened.close().await;
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn browser_starts_are_bound_to_the_run_the_admin_saw(pool: PgPool) {
    let a = admin(&pool, "Operator").await;
    let b = admin(&pool, "Second").await;
    let source = migration::register(&pool, a, "Example").await.unwrap();
    let (left, right) = tokio::join!(
        migration::start_if_current(&pool, a, source, None),
        migration::start_if_current(&pool, b, source, None)
    );
    let first = match (left, right) {
        (Ok(run), Err(Error::Stale)) | (Err(Error::Stale), Ok(run)) => run,
        results => panic!("duplicate initial start: {results:?}"),
    };
    assert_eq!(
        migration::start_if_current(&pool, a, source, Some(first)).await,
        Err(Error::Blocked)
    );
    migration::publish(&pool, a, source, first, &[section()])
        .await
        .unwrap();
    assert_eq!(
        migration::start_if_current(&pool, b, source, None).await,
        Err(Error::Stale)
    );
    let second = migration::start_if_current(&pool, b, source, Some(first))
        .await
        .unwrap();
    assert_ne!(second, first);
    assert_eq!(
        migration::start_if_current(&pool, a, source, Some(first)).await,
        Err(Error::Stale)
    );
    migration::publish(&pool, a, source, second, &[section()])
        .await
        .unwrap();
    assert_eq!(
        migration::start_if_current(&pool, a, source, Some(first)).await,
        Err(Error::Stale)
    );
    migration::finalize(&pool, a, source, second).await.unwrap();
    assert_eq!(
        migration::start_if_current(&pool, b, source, Some(second)).await,
        Err(Error::Blocked)
    );
    assert_eq!(
        migration::report(&pool, b, source)
            .await
            .unwrap()
            .unwrap()
            .id,
        second
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn racing_start_and_approval_cannot_both_win(pool: PgPool) {
    let (a, source, run) = queued(&pool).await;
    let b = admin(&pool, "Another").await;
    migration::publish(&pool, a, source, run, &[section()])
        .await
        .unwrap();
    let results = tokio::join!(
        migration::start(&pool, a, source),
        migration::finalize(&pool, b, source, run)
    );
    assert!(
        matches!(
            results,
            (Ok(_), Err(Error::Stale)) | (Err(Error::Blocked), Ok(_))
        ),
        "{results:?}"
    );
    let latest = migration::report(&pool, b, source).await.unwrap().unwrap();
    match results {
        (Ok(new), _) => assert_eq!((latest.id, latest.final_job), (new, None)),
        (_, Ok(job)) => assert_eq!((latest.id, latest.final_job), (run, Some(job))),
        _ => unreachable!(),
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn details_page_same_named_objects_by_id_within_the_exact_group(pool: PgPool) {
    let (a, source, run) = queued(&pool).await;
    let history = Section {
        available: Some(51),
        entries: (10..=60).rev().map(confirmed).collect(),
        ..section()
    };
    let favorites = Section {
        category: "Favorites".into(),
        ..section()
    };
    migration::publish(&pool, a, source, run, &[history, favorites])
        .await
        .unwrap();
    let report = migration::report(&pool, a, source).await.unwrap().unwrap();
    let group = report
        .groups
        .iter()
        .find(|g| g.category == "History")
        .unwrap()
        .id;
    let first = migration::details(&pool, a, source, run, group, 0)
        .await
        .unwrap();
    assert_eq!((first.total, first.items.len()), (51, 50));
    assert_eq!(first.items[0].object.id, Uuid::from_u128(10));
    let last = migration::details(&pool, a, source, run, group, 50)
        .await
        .unwrap();
    assert_eq!(last.items, [confirmed(60)]);
    let after = migration::details(&pool, a, source, run, group, 51)
        .await
        .unwrap();
    assert_eq!(after.total, 51);
    assert!(after.items.is_empty());
    assert!(matches!(
        migration::details(&pool, a, source, run, Uuid::nil(), 0).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        migration::details(&pool, a, source, run, group, -1).await,
        Err(Error::Invalid)
    ));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn missing_values_incomplete_counts_or_any_conflict_block_approval(pool: PgPool) {
    let (a, source, _) = queued(&pool).await;
    let mut conflict = section();
    conflict.entries[0].outcome = Outcome::Conflict;
    conflict.entries[0].reason = Reason::Ambiguous;
    for incomplete in [
        Section {
            available: None,
            ..section()
        },
        Section {
            available: Some(2),
            ..section()
        },
        conflict,
    ] {
        let run = migration::start(&pool, a, source).await.unwrap();
        migration::publish(&pool, a, source, run, &[incomplete])
            .await
            .unwrap();
        assert_eq!(
            migration::finalize(&pool, a, source, run).await,
            Err(Error::Blocked)
        );
        let report = migration::report(&pool, a, source).await.unwrap().unwrap();
        assert_eq!(report.state, State::Blocked);
        assert!(report.final_job.is_none());
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn malformed_or_duplicate_results_cannot_partly_publish(pool: PgPool) {
    let (a, source, run) = queued(&pool).await;
    let mut mismatched = section();
    mismatched.entries[0].reason = Reason::AccessDenied;
    let mut no_target = section();
    no_target.entries[0].target = None;
    for invalid in [
        Section {
            available: Some(0),
            ..section()
        },
        Section {
            inaccessible: Some(-1),
            ..section()
        },
        Section {
            category: "https://example.invalid/path".into(),
            ..section()
        },
        Section {
            account: label(4, "name@example.invalid"),
            ..section()
        },
        Section {
            entries: vec![confirmed(10), confirmed(10)],
            available: Some(2),
            ..section()
        },
        mismatched,
        no_target,
    ] {
        assert_eq!(
            migration::publish(&pool, a, source, run, &[invalid]).await,
            Err(Error::Invalid)
        );
    }
    assert_eq!(
        migration::publish(&pool, a, source, run, &[section(), section()]).await,
        Err(Error::Invalid)
    );
    let pending = migration::report(&pool, a, source).await.unwrap().unwrap();
    assert_eq!(pending.state, State::Queued);
    assert!(pending.groups.is_empty());
    migration::publish(&pool, a, source, run, &[section()])
        .await
        .unwrap();
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn only_enabled_admins_can_read_or_enqueue(pool: PgPool) {
    let (a, s, r) = queued(&pool).await;
    let user = accounts::create_pending_user(&pool, a, "Reader")
        .await
        .unwrap();
    let disabled = admin(&pool, "Former").await;
    sqlx::query("UPDATE users SET enabled=false WHERE id=$1")
        .bind(disabled)
        .execute(&pool)
        .await
        .unwrap();
    for actor in [user, disabled] {
        assert_eq!(
            migration::sources(&pool, actor).await,
            Err(Error::Forbidden)
        );
        assert_eq!(
            migration::register(&pool, actor, "Other").await,
            Err(Error::Forbidden)
        );
        assert_eq!(
            migration::report(&pool, actor, s).await,
            Err(Error::Forbidden)
        );
        assert!(matches!(
            migration::details(&pool, actor, s, r, Uuid::nil(), 0).await,
            Err(Error::Forbidden)
        ));
        assert_eq!(
            migration::start(&pool, actor, s).await,
            Err(Error::Forbidden)
        );
        assert_eq!(
            migration::publish(&pool, actor, s, r, &[section()]).await,
            Err(Error::Forbidden)
        );
        assert_eq!(
            migration::finalize(&pool, actor, s, r).await,
            Err(Error::Forbidden)
        );
    }
    assert_eq!(
        migration::start(&pool, a, Uuid::nil()).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        migration::register(&pool, a, "http://example.invalid").await,
        Err(Error::Invalid)
    );
    let report = migration::report(&pool, a, s).await.unwrap().unwrap();
    assert_eq!((report.id, report.state), (r, State::Queued));
}
