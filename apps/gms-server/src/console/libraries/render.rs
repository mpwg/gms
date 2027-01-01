// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{
    Art, Browser, Html, LIBRARIES, Settings, Text, Uuid, library_problems, library_titles,
    view::{escape, frame},
};
use gms_store::{browse::Page, catalog::ItemKind};
use std::fmt::Write;

fn choices(out: &mut String, label: &str, name: &str, options: &[(&str, &str)], selected: &str) {
    write!(out, r#"<label>{label}<select name="{name}">"#).unwrap();
    for &(value, text) in options {
        let mark = if value == selected { " selected" } else { "" };
        write!(out, r#"<option value="{value}"{mark}>{text}</option>"#).unwrap();
    }
    out.push_str("</select></label>");
}

fn providers(out: &mut String, browser: &Browser, path: &str, data: &Settings) {
    let text = [("tmdb", "TMDB"), ("tvdb", "TVDB"), ("", "None")];
    let art = [
        ("tmdb", "TMDB"),
        ("tvdb", "TVDB"),
        ("fanart", "Fanart"),
        ("", "None"),
    ];
    write!(out,r#"<div class="columns"><section><h2>Text</h2>{}
        <label>Default language<input name="default_language" value="{}" required maxlength="16"></label>
        <label>Fallback languages, comma-separated<input name="fallbacks" value="{}"></label>"#,
        browser.start_form(&format!("{path}/text")),escape(&data.default_language),escape(&data.fallbacks.join(", "))).unwrap();
    for (i, (label, name)) in [("First", "text_first"), ("Second", "text_second")]
        .iter()
        .enumerate()
    {
        let value = match data.text_providers.get(i) {
            Some(Text::Tmdb) => "tmdb",
            Some(Text::Tvdb) => "tvdb",
            None => "",
        };
        choices(
            out,
            label,
            name,
            if i == 0 { &text[..2] } else { &text },
            value,
        );
    }
    write!(
        out,
        r#"<button>Save text settings</button></form></section><section><h2>Images</h2>{}"#,
        browser.start_form(&format!("{path}/artwork"))
    )
    .unwrap();
    for (i, (label, name)) in [
        ("First", "art_first"),
        ("Second", "art_second"),
        ("Third", "art_third"),
    ]
    .iter()
    .enumerate()
    {
        let value = match data.artwork_providers.get(i) {
            Some(Art::Tmdb) => "tmdb",
            Some(Art::Tvdb) => "tvdb",
            Some(Art::Fanart) => "fanart",
            None => "",
        };
        choices(
            out,
            label,
            name,
            if i == 0 { &art[..3] } else { &art },
            value,
        );
    }
    out.push_str("<button>Save image settings</button></form><p>Choose each provider once, in priority order. Leave unused positions at the end.</p></section></div>");
}

pub(super) fn settings(
    browser: &Browser,
    data: &Settings,
    editable: bool,
    error: Option<(Uuid, &str)>,
) -> Html<String> {
    let path = format!("{LIBRARIES}/{}", data.library.id);
    let mut out = format!(
        r#"<a href="{LIBRARIES}">All libraries</a><h2 class="name">{}</h2>
        <nav class="subnav" aria-label="Library"><a href="{path}/titles">Edit titles</a><a href="{path}/problems">Review assignments</a></nav>
        <section><h2>Media roots</h2>"#,
        escape(&data.library.name)
    );
    if data.roots.is_empty() {
        out.push_str("<p>No media roots configured.</p>");
    } else if editable {
        out.push_str("<p>Changing a directory hides its files until the next scan. A different physical directory requires fresh assignments.</p>");
    } else {
        out.push_str("<p>Set GMS_LIBRARY_ROOT to allow directory changes.</p>");
    }
    for root in &data.roots {
        let id = root.id;
        let directory = escape(&root.path);
        if !editable {
            write!(out, "<p>{directory}</p>").unwrap();
            continue;
        }
        let invalid = if let Some((_, reason)) = error.filter(|(target, _)| *target == id) {
            write!(
                out,
                r#"<p id="error-{id}" role="alert">{}</p>"#,
                escape(reason)
            )
            .unwrap();
            format!(r#" aria-invalid="true" aria-describedby="error-{id}""#)
        } else {
            String::new()
        };
        write!(out,r#"{}<input type="hidden" name="generation" value="{}"><label>Directory<input name="path" value="{directory}"{invalid} required></label><button>Save directory</button></form>"#,
            browser.start_form(&format!("{path}/roots/{id}")),root.scan_generation).unwrap();
    }
    out.push_str("</section>");
    providers(&mut out, browser, &path, data);
    Html(frame(browser, LIBRARIES, &path, &out))
}

fn listing(
    browser: &Browser,
    config: &Settings,
    resource: &str,
    title: &str,
    rows: &str,
    (offset, size, total): (i64, i64, i64),
) -> Html<String> {
    let base = format!("{LIBRARIES}/{}", config.library.id);
    let path = format!("{base}/{resource}");
    let mut out = format!(
        r#"<a href="{base}">{}</a><section class="listing"><h2>{title} ({total})</h2>"#,
        escape(&config.library.name)
    );
    if rows.is_empty() {
        out.push_str("<p>No entries on this page.</p>");
    } else {
        write!(out, "<ul>{rows}</ul>").unwrap();
    }
    out.push_str("</section>");
    if offset > 0 {
        write!(
            out,
            r#"<a href="{path}?offset={}">Previous</a> "#,
            (offset - size).max(0)
        )
        .unwrap();
    }
    if offset.saturating_add(size) < total {
        write!(out, r#"<a href="{path}?offset={}">Next</a>"#, offset + size).unwrap();
    }
    Html(frame(
        browser,
        LIBRARIES,
        &format!("{path}?offset={offset}"),
        &out,
    ))
}

pub(super) fn titles(
    browser: &Browser,
    config: &Settings,
    titles: &Page<library_titles::Title>,
    offset: i64,
) -> Html<String> {
    let mut rows = String::new();
    for item in &titles.items {
        let kind = match item.kind {
            ItemKind::Movie => "Movie",
            ItemKind::Series => "Series",
            ItemKind::Season => "Season",
            ItemKind::Episode => "Episode",
        };
        write!(rows,r#"<li><a href="{LIBRARIES}/{}/titles/{}?language={}">{}</a><small>{kind}</small></li>"#,config.library.id,item.id,escape(&config.default_language),escape(&item.name)).unwrap();
    }
    listing(
        browser,
        config,
        "titles",
        "Titles",
        &rows,
        (offset, library_titles::PAGE_SIZE, titles.total),
    )
}

pub(super) fn problems(
    browser: &Browser,
    config: &Settings,
    problems: &Page<library_problems::Problem>,
    offset: i64,
) -> Html<String> {
    let mut rows = String::new();
    for p in &problems.items {
        write!(
            rows,
            "<li><div>{}<small>{}</small></div></li>",
            escape(&p.relative_path),
            escape(&p.reason.to_string())
        )
        .unwrap();
    }
    listing(
        browser,
        config,
        "problems",
        "Assignment issues",
        &rows,
        (offset, library_problems::PAGE_SIZE, problems.total),
    )
}
