// SPDX-License-Identifier: AGPL-3.0-or-later

//! Server-rendered administration. Only encoded text, generated identifiers
//! and constants may enter HTML. There is no client-side application.

use super::{Browser, HOME, LOGIN, LOGOUT, PAGES};
use axum::http::StatusCode;
use gms_store::overview::Overview;
use std::{collections::HashSet, fmt::Write};
use uuid::Uuid;

const BRAND: &str = r#"<div class="brand"><svg aria-hidden="true" width="36" height="36" viewBox="0 0 40 40" fill="currentColor"><path d="M37 18H20l7-13a17 17 0 0 1 10 13ZM9 6a17 17 0 0 1 15-2l-8 15ZM4 26A17 17 0 0 1 7 8l9 15ZM5 29l13-4 9 10a17 17 0 0 1-22-6ZM37 21a17 17 0 0 1-7 13L19 21Z"/></svg><span>Géhri <small>Media Server</small></span></div>"#;

pub(super) fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn document(title: &str, body: &str) -> String {
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{title} · Géhri Media Server</title><link rel="stylesheet" href="/admin/style.css"></head><body>{body}</body></html>"#
    )
}

pub(super) fn login(proof: &str) -> String {
    document(
        "Sign in",
        &format!(
            r#"<main class="entry">{BRAND}<h1>Administration</h1>
    <form method="post" action="{LOGIN}">
    <input type="hidden" name="proof" value="{proof}">
    <label>Username<input name="username" autocomplete="username" required></label>
    <label>Password<input type="password" name="password" autocomplete="current-password" required></label>
    <button>Sign in</button></form></main>"#
        ),
    )
}

pub(super) fn error(status: StatusCode) -> String {
    let message = match status {
        StatusCode::UNAUTHORIZED => "Check your username and password.",
        StatusCode::FORBIDDEN => {
            "Administrator access and a valid form are required. Sign in again to continue."
        }
        StatusCode::MISDIRECTED_REQUEST => "Open the configured server address.",
        StatusCode::BAD_REQUEST => "Check the form and try again.",
        StatusCode::NOT_FOUND => "The requested record is no longer available.",
        StatusCode::CONFLICT => {
            "This action is no longer available. Reload the current report before trying again."
        }
        _ => {
            "Administration is unavailable. Check the server configuration and database connection."
        }
    };
    document(
        "Request failed",
        &format!(
            r#"<main class="entry">{BRAND}<h1>Request failed</h1><p role="alert">{message}</p><a href="{LOGIN}">Return to sign in</a></main>"#
        ),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Worker {
    Unconfigured,
    Reachable,
    Unavailable,
}

pub(super) struct Dashboard {
    pub(super) data: Overview,
    pub(super) scanning: Vec<Uuid>,
    pub(super) remuxes: HashSet<Uuid>,
    pub(super) worker: Worker,
    pub(super) managers: bool,
}

pub(super) fn frame(browser: &Browser, path: &str, refresh: &str, content: &str) -> String {
    let mut nav = String::new();
    let mut title = "";
    for (href, label) in PAGES {
        let current = if href == path {
            title = label;
            r#" aria-current="page""#
        } else {
            ""
        };
        write!(nav, r#"<a href="{href}"{current}>{label}</a>"#).unwrap();
    }
    let body = format!(
        r##"<a class="skip" href="#content">Skip to content</a>
        <header>{BRAND}<nav aria-label="Administration">{nav}</nav>
        <form action="{LOGOUT}" method="post"><input type="hidden" name="proof" value="{}"><span>{}</span><button class="quiet">Sign out</button></form></header>
        <main id="content" tabindex="-1"><div class="heading"><h1>{title}</h1><a href="{}" class="refresh">Refresh</a></div>{content}</main>"##,
        browser.proof(LOGOUT),
        escape(&browser.session.username),
        escape(refresh)
    );
    document(title, &body)
}

impl Dashboard {
    pub(super) fn render(&self, browser: &Browser, path: &str) -> String {
        let mut body = String::new();
        match path {
            HOME => self.overview(&mut body),
            "/admin/libraries" => self.libraries(&mut body),
            "/admin/server" => self.server(&mut body),
            _ => unreachable!("only registered dashboard routes are rendered"),
        };
        frame(browser, path, path, &body)
    }

    fn overview(&self, out: &mut String) {
        let data = &self.data;
        if self.worker == Worker::Unavailable {
            out.push_str(r#"<section role="status"><h2>HLS worker · Unavailable</h2><p>Direct Play remains available. Check the worker and socket configuration.</p></section>"#);
        }
        write!(out,r#"<dl class="stats"><div><dt>Active streams</dt><dd>{}</dd></div><div><dt>Libraries</dt><dd>{}</dd></div><div><dt>Accounts</dt><dd>{}</dd></div></dl>"#,data.active_streams,data.libraries.len(),data.users).unwrap();
        out.push_str(r#"<section><h2>Now playing</h2>"#);
        if data.streams.is_empty() {
            out.push_str("<p>No active streams.</p>");
        } else {
            if data.active_streams > data.streams.len() as i64 {
                out.push_str("<p>Showing the 50 most recently active streams.</p>");
            }
            out.push_str("<ul>");
            for stream in &data.streams {
                let mode = if stream
                    .play_session_id
                    .is_some_and(|id| self.remuxes.contains(&id))
                {
                    "Remux"
                } else {
                    "Direct Play"
                };
                write!(out,r#"<li><div><strong>{}</strong><small>{}</small></div><div>{}<small>{}</small></div><span class="live">{mode}</span></li>"#,escape(&stream.title),escape(&stream.library),escape(&stream.username),escape(&stream.device)).unwrap();
            }
            out.push_str("</ul>");
        }
        out.push_str(r#"</section><div class="split"><section><h2>Library scans</h2>"#);
        if self.scanning.is_empty() {
            out.push_str("<p>No scans in progress.</p>");
        } else {
            out.push_str("<ul>");
            for library in &data.libraries {
                if self.scanning.contains(&library.id) {
                    write!(
                        out,
                        r#"<li><strong>{}</strong><span class="live">Scanning</span></li>"#,
                        escape(&library.name)
                    )
                    .unwrap();
                }
            }
            out.push_str("</ul>");
        }
        out.push_str("</section><section><h2>Scan reports</h2>");
        if data.incidents.is_empty() {
            out.push_str("<p>No issues reported.</p>");
        } else {
            out.push_str("<ul>");
            for incident in &data.incidents {
                let status = if incident.current {
                    "Latest scan"
                } else {
                    "Past scan"
                };
                write!(out,r#"<li><div><strong>{}</strong><small>{status} · {}</small>Rejected containers {} · Symbolic links {}</div></li>"#,escape(&incident.library),escape(&incident.recorded_at),incident.rejected_containers,incident.symbolic_links).unwrap();
            }
            out.push_str("</ul>");
        }
        out.push_str("</section></div>");
    }

    fn libraries(&self, out: &mut String) {
        out.push_str("<section><h2>Media libraries</h2>");
        if self.data.libraries.is_empty() {
            out.push_str("<p>No libraries configured.</p>");
        } else {
            out.push_str("<ul>");
            for library in &self.data.libraries {
                let kind = match library.kind.as_str() {
                    "movies" => "Movies",
                    "shows" => "TV series",
                    other => other,
                };
                write!(
                    out,
                    r#"<li><a href="/admin/libraries/{}">{}</a><span>{}</span></li>"#,
                    library.id,
                    escape(&library.name),
                    escape(kind)
                )
                .unwrap();
            }
            out.push_str("</ul>");
        }
        out.push_str("</section>");
    }

    fn server(&self, out: &mut String) {
        let configured = |set| if set { "Configured" } else { "Not configured" };
        let worker = match self.worker {
            Worker::Unconfigured => "Not configured",
            Worker::Reachable => "Reachable",
            Worker::Unavailable => "Unavailable",
        };
        write!(out,r#"<section><h2>Server configuration</h2><dl class="settings">
        <div><dt>Géhri Media Server</dt><dd>{}</dd></div><div><dt>HLS worker</dt><dd>{}</dd></div>
        <div><dt>Library managers</dt><dd>{}</dd></div><div><dt>Video transcoding</dt><dd>Unavailable</dd></div>
        </dl></section>"#,env!("CARGO_PKG_VERSION"),worker,configured(self.managers)).unwrap();
    }
}
