// SPDX-License-Identifier: AGPL-3.0-or-later

//! Common request and output boundaries for browser forms.

use crate::PublicOrigin;
use axum::http::{HeaderMap, StatusCode, header};

impl PublicOrigin {
    pub(crate) fn check(&self, headers: &HeaderMap, post: bool) -> Result<(), StatusCode> {
        let canonical = self.as_str();
        let (_, authority) = canonical
            .split_once("://")
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if headers.get_all(header::HOST).iter().count() != 1
            || !headers[header::HOST]
                .as_bytes()
                .eq_ignore_ascii_case(authority.as_bytes())
        {
            return Err(StatusCode::MISDIRECTED_REQUEST);
        }
        if post
            && (headers.get_all(header::ORIGIN).iter().count() != 1
                || headers[header::ORIGIN] != canonical)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }
}

pub(super) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut found = None;
    for line in headers.get_all(header::COOKIE) {
        for piece in line.to_str().ok()?.split(';') {
            let Some((key, value)) = piece.trim().split_once('=') else {
                continue;
            };
            if key == name
                && (found.replace(value).is_some()
                    || value.len() != 64
                    || !value.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return None;
            }
        }
    }
    found
}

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
