// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read immutable migration reports and submit separate trial and final requests.

use super::{
    Browser,
    browser::Change,
    reject,
    view::{escape, frame},
};
use axum::{
    Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use gms_store::migration::{self, Error, Group, State as RunState};
use sqlx::PgPool;
use std::fmt::Write;
use uuid::Uuid;

pub(super) const INDEX: &str = "/admin/migration";

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route(INDEX, get(sources))
        .route("/admin/migration/{source}", get(report))
        .route(
            "/admin/migration/{source}/runs/{run}/groups/{group}",
            get(details),
        )
        .route("/admin/migration/{source}/trial", post(first_trial))
        .route(
            "/admin/migration/{source}/runs/{run}/trial",
            post(new_trial),
        )
        .route(
            "/admin/migration/{source}/runs/{run}/finalize",
            post(finalize),
        )
}

type Page = Result<Html<String>, Response>;

fn error(e: Error) -> Response {
    reject(match e {
        Error::Forbidden => StatusCode::FORBIDDEN,
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::Stale | Error::Blocked => StatusCode::CONFLICT,
        Error::Database => StatusCode::SERVICE_UNAVAILABLE,
    })
}

async fn sources(State(pool): State<PgPool>, browser: Browser) -> Page {
    let sources = migration::sources(&pool, browser.session.user_id)
        .await
        .map_err(error)?;
    let mut body = String::from("<section><h2>Plex sources</h2>");
    if sources.is_empty() {
        body.push_str("<p>No Plex sources registered.</p>");
    } else {
        body.push_str("<ul>");
        for source in sources {
            write!(
                body,
                r#"<li><div><a href="{INDEX}/{}">{}</a><small>{}</small></div></li>"#,
                source.id,
                escape(&source.name),
                source.id
            )
            .unwrap();
        }
        body.push_str("</ul>");
    }
    body.push_str("</section>");
    Ok(Html(frame(&browser, INDEX, INDEX, &body)))
}

async fn report(State(pool): State<PgPool>, browser: Browser, Path(source): Path<Uuid>) -> Page {
    let source = migration::sources(&pool, browser.session.user_id)
        .await
        .map_err(error)?
        .into_iter()
        .find(|row| row.id == source)
        .ok_or_else(|| error(Error::NotFound))?;
    let path = format!("{INDEX}/{}", source.id);
    let mut body = format!(
        r#"<a href="{INDEX}">Plex sources</a><h2 class="name">{}</h2>"#,
        escape(&source.name)
    );
    write!(body,"<p>Source · {}</p><p>Requests are queued for the importer. This build cannot connect to Plex or switch servers.</p>",source.id).unwrap();
    if let Some(report) = migration::report(&pool, browser.session.user_id, source.id)
        .await
        .map_err(error)?
    {
        let current = format!("{path}/runs/{}", report.id);
        let status = match report.state {
            RunState::Queued => "Trial queued",
            RunState::Blocked => "Review incomplete",
            RunState::Ready => "Ready for approval",
            RunState::FinalQueued => "Final sync queued",
        };
        write!(
            body,
            r#"<section class="listing"><h2>{status}</h2><p>Trial · {}</p>"#,
            report.id
        )
        .unwrap();
        if let Some(job) = report.final_job {
            write!(body, "<p>Final sync request · {job}</p>").unwrap();
        } else if report.state == RunState::Blocked {
            body.push_str(
                "<p>Resolve conflicts and account for all available entries before approval.</p>",
            );
        }
        body.push_str("</section>");
        for group in &report.groups {
            let details = format!("{path}/runs/{}/groups/{}", report.id, group.id);
            write!(
                body,
                r#"<section><h2><a href="{details}">{}</a></h2>{}{}</section>"#,
                escape(&group.category),
                scope(group),
                counts(group)
            )
            .unwrap();
        }
        if report.state == RunState::Ready {
            write!(body,r#"<section><h2>Final sync</h2>{}<label class="choice"><input type="checkbox" name="confirm" value="yes" required>I approve the confirmed records in trial {}. Skipped and inaccessible records are excluded.</label><button>Queue final sync</button></form></section>"#,browser.start_form(&format!("{current}/finalize")),report.id).unwrap();
        }
        if matches!(report.state, RunState::Ready | RunState::Blocked) {
            write!(body,r#"<section><h2>New trial</h2><p>A new trial replaces this review and invalidates its approval form.</p>{}<button class="quiet">Queue another trial</button></form></section>"#,browser.start_form(&format!("{current}/trial"))).unwrap();
        }
    } else {
        write!(body,r#"<section class="listing"><h2>Trial import</h2>{}<button>Queue trial</button></form></section>"#,browser.start_form(&format!("{path}/trial"))).unwrap();
    }
    Ok(Html(frame(&browser, INDEX, &path, &body)))
}

#[derive(serde::Deserialize)]
struct Pagination {
    #[serde(default)]
    offset: i64,
}

async fn details(
    State(pool): State<PgPool>,
    browser: Browser,
    Path((source, run, group)): Path<(Uuid, Uuid, Uuid)>,
    Query(page): Query<Pagination>,
) -> Page {
    let actor = browser.session.user_id;
    let path = format!("{INDEX}/{source}");
    let url = format!("{path}/runs/{run}/groups/{group}");
    let report = migration::report(&pool, actor, source)
        .await
        .map_err(error)?
        .filter(|r| r.id == run)
        .ok_or_else(|| error(Error::Stale))?;
    let group = report
        .groups
        .iter()
        .find(|row| row.id == group)
        .ok_or_else(|| error(Error::NotFound))?;
    let rows = migration::details(&pool, actor, source, run, group.id, page.offset)
        .await
        .map_err(error)?;
    let mut body = format!(
        r#"<a href="{path}">Trial report</a><section class="listing"><h2>{}</h2><small>Trial · {run}</small>{}{}</section>"#,
        escape(&group.category),
        scope(group),
        counts(group)
    );
    for row in rows.items {
        write!(
            body,
            "<section><h2>{}</h2><small>{}</small><p>{} · {}</p>",
            escape(&row.object.name),
            row.object.id,
            row.outcome,
            row.reason
        )
        .unwrap();
        if let Some(target) = row.target {
            write!(
                body,
                "<p>Target · {}<small>{}</small></p>",
                escape(&target.name),
                target.id
            )
            .unwrap();
        }
        body.push_str("</section>");
    }
    let size = migration::PAGE_SIZE;
    if page.offset > 0 {
        write!(
            body,
            r#"<a href="{url}?offset={}">Previous</a> "#,
            (page.offset - size).max(0)
        )
        .unwrap();
    }
    if page.offset.saturating_add(size) < rows.total {
        write!(
            body,
            r#"<a href="{url}?offset={}">Next</a>"#,
            page.offset + size
        )
        .unwrap();
    }
    Ok(Html(frame(
        &browser,
        INDEX,
        &format!("{url}?offset={}", page.offset),
        &body,
    )))
}

signed_form!(Trial {});
signed_form!(Approval { confirm: String });
type Updated = Result<Redirect, Response>;

fn action_error(browser: &Browser, source: Uuid, failure: Error) -> Response {
    if !matches!(failure, Error::Stale | Error::Blocked) {
        return error(failure);
    }
    let path = format!("{INDEX}/{source}");
    let body = format!(
        r#"<section><h2>Review required</h2><p role="alert">This action is no longer available. Review the current trial before continuing.</p><a href="{path}">Open current report</a></section>"#
    );
    (
        StatusCode::CONFLICT,
        Html(frame(browser, INDEX, &path, &body)),
    )
        .into_response()
}

async fn first_trial(
    State(pool): State<PgPool>,
    Path(source): Path<Uuid>,
    Change(browser, _): Change<Trial>,
) -> Updated {
    trial(&pool, browser, source, None).await
}

async fn new_trial(
    State(pool): State<PgPool>,
    Path((source, run)): Path<(Uuid, Uuid)>,
    Change(browser, _): Change<Trial>,
) -> Updated {
    trial(&pool, browser, source, Some(run)).await
}

async fn trial(pool: &PgPool, browser: Browser, source: Uuid, expected: Option<Uuid>) -> Updated {
    migration::start_if_current(pool, browser.session.user_id, source, expected)
        .await
        .map_err(|e| action_error(&browser, source, e))?;
    Ok(Redirect::to(&format!("{INDEX}/{source}")))
}

async fn finalize(
    State(pool): State<PgPool>,
    Path((source, run)): Path<(Uuid, Uuid)>,
    Change(browser, approval): Change<Approval>,
) -> Updated {
    if approval.confirm != "yes" {
        return Err(error(Error::Invalid));
    }
    migration::finalize(&pool, browser.session.user_id, source, run)
        .await
        .map_err(|e| action_error(&browser, source, e))?;
    Ok(Redirect::to(&format!("{INDEX}/{source}")))
}

fn scope(group: &Group) -> String {
    format!(
        "<p>Account · {}<small>{}</small></p><p>Library · {}<small>{}</small></p>",
        escape(&group.account.name),
        group.account.id,
        escape(&group.library.name),
        group.library.id
    )
}

fn counts(group: &Group) -> String {
    let mut out = String::from(r#"<dl class="settings">"#);
    for (label, n) in [
        ("Available", group.available),
        ("Confirmed", Some(group.confirmed)),
        ("Skipped", Some(group.skipped)),
        ("Inaccessible", group.inaccessible),
        ("Conflicts", Some(group.conflicts)),
    ] {
        let value = n.map_or_else(|| "Unknown".to_owned(), |count| count.to_string());
        write!(out, "<div><dt>{label}</dt><dd>{value}</dd></div>").unwrap();
    }
    out.push_str("</dl>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use gms_store::migration::Source;

    #[test]
    fn unknown_coverage_and_conflicts_are_distinct_from_confirmed_transfers() {
        let label = || Source {
            id: Uuid::new_v4(),
            name: "Archive".into(),
        };
        let group = Group {
            id: Uuid::new_v4(),
            account: label(),
            library: label(),
            category: "History".into(),
            available: Some(3),
            confirmed: 0,
            skipped: 2,
            conflicts: 1,
            inaccessible: None,
        };
        let html = counts(&group);
        for (label, value) in [
            ("Available", "3"),
            ("Confirmed", "0"),
            ("Skipped", "2"),
            ("Conflicts", "1"),
            ("Inaccessible", "Unknown"),
        ] {
            assert!(
                html.contains(&format!("<dt>{label}</dt><dd>{value}</dd>")),
                "{label}"
            );
        }
    }
}
