// SPDX-License-Identifier: AGPL-3.0-or-later

//! Migration controls operate on immutable, synthetic source reports (#84).

use super::{Library, PgPool, StatusCode, get, header, sign_in, submit, web};
use gms_store::migration::{self, Entry, Outcome, Reason, Section, Source, State};
use uuid::Uuid;

const INDEX: &str = "/admin/migration";
fn label(name: &str) -> Source {
    Source {
        id: Uuid::new_v4(),
        name: name.into(),
    }
}

fn history(conflict: bool) -> Section {
    let (outcome, reason) = if conflict {
        (Outcome::Conflict, Reason::Ambiguous)
    } else {
        (Outcome::Confirmed, Reason::Matched)
    };
    Section {
        account: label("Casey"),
        library: label("Films"),
        category: "History".into(),
        available: Some(1),
        inaccessible: Some(0),
        entries: vec![Entry {
            object: label("Quartz & Amber"),
            target: Some(label("Amber 2026")),
            outcome,
            reason,
        }],
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn empty_sources_do_not_offer_an_unavailable_import_or_a_cutover(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let page = get(&app, INDEX, &cookie).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.html.contains("No Plex sources registered."));
    assert!(!page.html.contains("/trial") && !page.html.contains("/finalize"));
    let path = format!("{INDEX}/{}", Uuid::new_v4());
    assert_eq!(get(&app, &path, "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(
        get(&app, &path, &cookie).await.status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn a_conflicting_record_appears_with_its_candidate_but_never_as_a_confirmed_transfer(
    pool: PgPool,
) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let source = migration::register(&pool, movie.admin, "Test archive")
        .await
        .unwrap();
    let path = format!("{INDEX}/{source}");
    let sources = get(&app, INDEX, &cookie).await;
    assert!(sources.html.contains(&path) && sources.html.contains("Test archive"));
    let before = get(&app, &path, &cookie).await;
    let queued = submit(&app, &cookie, &before, &format!("{path}/trial"), "").await;
    assert_eq!(queued.status, StatusCode::SEE_OTHER);
    assert_eq!(queued.headers[header::LOCATION], path);
    let replay = submit(&app, &cookie, &before, &format!("{path}/trial"), "").await;
    assert_eq!(replay.status, StatusCode::CONFLICT);
    assert!(replay.html.contains(&format!("href=\"{path}\"")));
    let run = migration::report(&pool, movie.admin, source)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.state, State::Queued);
    let trial = get(&app, &path, &cookie).await;
    assert!(trial.html.contains("Trial queued") && !trial.html.contains("/finalize"));
    let mut skipped = history(false);
    skipped.category = "Ratings".into();
    skipped.entries[0].target = None;
    skipped.entries[0].outcome = Outcome::Skipped;
    skipped.entries[0].reason = Reason::Excluded;
    let sections = [history(true), skipped];
    migration::publish(&pool, movie.admin, source, run.id, &sections)
        .await
        .unwrap();
    let report = migration::report(&pool, movie.admin, source)
        .await
        .unwrap()
        .unwrap();
    let summary = get(&app, &path, &cookie).await;
    assert_eq!(summary.status, StatusCode::OK);
    for marker in [
        "Casey",
        "Films",
        "History",
        "Ratings",
        "<dt>Confirmed</dt><dd>0</dd>",
        "<dt>Conflicts</dt><dd>1</dd>",
        "<dt>Skipped</dt><dd>1</dd>",
    ] {
        assert!(summary.html.contains(marker), "missing {marker}");
    }
    assert!(!summary.html.contains("/finalize"));
    for group in report.groups {
        let url = format!("{path}/runs/{}/groups/{}", run.id, group.id);
        assert!(summary.html.contains(&url));
        let page = get(&app, &url, &cookie).await;
        assert_eq!(page.status, StatusCode::OK);
        assert!(page.html.contains("Quartz &amp; Amber"));
        if group.category == "History" {
            assert!(page.html.contains("Amber 2026") && page.html.contains("Ambiguous match"));
        } else {
            assert!(page.html.contains("Excluded by policy") && !page.html.contains("Amber 2026"));
        }
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires a disposable PostgreSQL cluster"]
async fn stale_confirmation_never_approves_the_next_run_and_retries_keep_one_job(pool: PgPool) {
    let movie = Library::new(&pool, "mp4").await;
    let app = web(&movie);
    let cookie = sign_in(&app).await;
    let source = migration::register(&pool, movie.admin, "Local archive")
        .await
        .unwrap();
    let path = format!("{INDEX}/{source}");
    let ready = || async {
        let run = migration::start(&pool, movie.admin, source).await.unwrap();
        migration::publish(&pool, movie.admin, source, run, &[history(false)])
            .await
            .unwrap();
        let page = get(&app, &path, &cookie).await;
        assert!(page.html.contains(&run.to_string()));
        (page, format!("{path}/runs/{run}/finalize"))
    };
    let (old, stale) = ready().await;
    let (latest, url) = ready().await;
    assert_ne!(stale, url);
    let retry = stale.replace("/finalize", "/trial");
    let obsolete = submit(&app, &cookie, &old, &retry, "").await;
    assert_eq!(obsolete.status, StatusCode::CONFLICT);
    let changed = super::send(
        &app,
        &url,
        &cookie,
        super::ORIGIN,
        Some(format!("proof={}&confirm=yes", old.proof_for(&stale))),
    )
    .await;
    assert_eq!(changed.status, StatusCode::FORBIDDEN);
    let rejected = submit(&app, &cookie, &old, &stale, "confirm=yes").await;
    assert_eq!(rejected.status, StatusCode::CONFLICT);
    assert!(!rejected.html.contains("Final sync queued"));
    let pending = migration::report(&pool, movie.admin, source)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.state, State::Ready);
    assert!(url.contains(&pending.id.to_string()));
    assert_eq!(pending.final_job, None);
    assert_eq!(
        submit(&app, &cookie, &latest, &url, "").await.status,
        StatusCode::BAD_REQUEST
    );
    for data in ["confirm=no", "confirm=yes&confirm=yes"] {
        assert_eq!(
            submit(&app, &cookie, &latest, &url, data).await.status,
            StatusCode::BAD_REQUEST
        );
    }
    let attempts = tokio::join!(
        submit(&app, &cookie, &latest, &url, "confirm=yes"),
        submit(&app, &cookie, &latest, &url, "confirm=yes")
    );
    for result in [attempts.0, attempts.1] {
        assert_eq!(result.status, StatusCode::SEE_OTHER);
        assert_eq!(result.headers[header::LOCATION], path);
    }
    let final_run = migration::report(&pool, movie.admin, source)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(final_run.state, State::FinalQueued);
    assert_eq!(pending.id, final_run.id);
    let restart = gms_server::router(pool.clone())
        .await
        .unwrap()
        .layer(axum::Extension(
            super::ORIGIN.parse::<gms_server::PublicOrigin>().unwrap(),
        ));
    let page = get(&restart, &path, &cookie).await;
    assert!(
        page.html.contains(&pending.id.to_string())
            && page
                .html
                .contains(&final_run.final_job.unwrap().to_string())
    );
    assert!(page.html.contains("Final sync queued"));
    assert!(!page.html.contains("/finalize") && !page.html.contains("/trial"));
}
