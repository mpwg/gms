// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{Browser, Detail, FIELDS, Field, Target, view::escape};
use gms_store::library_titles::Image;
use std::fmt::Write;

pub(super) fn detail(browser: &Browser, target: &Target, data: &Detail) -> String {
    let path = target.path();
    let language = escape(&data.language);
    let mut out = format!(
        r#"<a href="/admin/libraries/{}/titles">All titles</a>
        <h2 class="name">{}</h2><div class="columns"><div>
        <section><h2>Text language</h2>
        <form method="get" action="{path}">
        <label>Language tag<input name="language" value="{language}" maxlength="16" required></label>
        <button class="quiet">Show translation</button></form>
        <p>Only text in this language is shown. Locked fields keep your changes when providers update.</p>
        </section>"#,
        target.library,
        escape(&data.title.name)
    );
    let base = format!("{path}/{language}");
    for (field, key, label) in FIELDS {
        let current = data.fields.iter().find(|f| f.field == field);
        let status = current.map_or("No translation", |f| source(&f.source, f.locked));
        let value = current.map(|f| escape(&f.value)).unwrap_or_default();
        let locked = current.is_some_and(|f| f.locked);
        let save = if locked {
            "Save changes"
        } else {
            "Save and lock"
        };
        let rows = if field == Field::Overview { 6 } else { 1 };
        let action = format!("{base}/text/{key}");
        write!(out, r#"<section><h2>{label}</h2><small>{status}</small>{}
            <label>{label} ({language})<textarea name="value" lang="{language}" rows="{rows}" required>
{value}</textarea></label>
            <button aria-label="{save} {label}">{save}</button></form>"#,
            browser.start_form(&format!("{action}/lock"))).unwrap();
        if locked {
            write!(
                out,
                r#"{}<button class="quiet" aria-label="Unlock {label}">Unlock</button></form>"#,
                browser.start_form(&format!("{action}/unlock"))
            )
            .unwrap();
        }
        out.push_str("</section>");
    }
    out.push_str("</div><div>");
    image(
        &mut out,
        browser,
        &base,
        "primary",
        "Poster",
        data.primary.as_ref(),
    );
    image(
        &mut out,
        browser,
        &base,
        "backdrop",
        "Backdrop",
        data.backdrop.as_ref(),
    );
    out.push_str("</div></div>");
    out
}

fn source(provider: &str, locked: bool) -> &'static str {
    if locked {
        return "Manual · Locked";
    }
    match provider {
        "tmdb" => "TMDB · Automatic",
        "tvdb" => "TVDB · Automatic",
        "fanart" => "Fanart.tv · Automatic",
        _ => "Automatic",
    }
}

fn image(
    out: &mut String,
    browser: &Browser,
    base: &str,
    kind: &str,
    label: &str,
    image: Option<&Image>,
) {
    write!(out, "<section><h2>{label}</h2>").unwrap();
    if let Some(image) = image {
        let url = format!("{base}/images/{kind}/{}", image.tag);
        let (action, button) = if image.locked {
            ("unlock", "Unlock")
        } else {
            ("lock", "Lock")
        };
        write!(
            out,
            r#"<small>{}</small><img class="poster" src="{url}" alt="Current {label}">
            {}<button class="quiet">{button} {label}</button></form>"#,
            source(&image.source, image.locked),
            browser.start_form(&format!("{url}/{action}"))
        )
        .unwrap();
    } else {
        out.push_str("<p>No image available.</p>");
    }
    out.push_str("</section>");
}
