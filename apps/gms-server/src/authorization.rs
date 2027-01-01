// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4 MediaBrowser credentials and client metadata.

use std::{borrow::Cow, collections::HashSet};

use crate::ApiResult;
use axum::http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use gms_store::api_keys::{self, MasterKey};
use percent_encoding::percent_decode_str;
use sqlx::PgPool;

#[derive(Default)]
pub(crate) struct Authorization {
    pub(crate) client: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) device: Option<String>,
    pub(crate) device_id: Option<String>,
    pub(crate) token: Option<String>,
}

/// Missing credentials are allowed on public routes. Malformed ones always fail.
pub(crate) fn parse(headers: &HeaderMap) -> Result<Authorization, StatusCode> {
    let mut values = headers.get_all(AUTHORIZATION).into_iter();
    let Some(header) = values.next() else {
        return Ok(Authorization::default());
    };
    if values.next().is_some() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let value = header.to_str().map_err(|_| StatusCode::UNAUTHORIZED)?;
    parse_credentials(value).ok_or(StatusCode::UNAUTHORIZED)
}

/// The built-in manager integrations duplicate the same token. Reject
/// conflicting credentials before either credential can be used.
pub(crate) fn integration(headers: &HeaderMap) -> Result<Authorization, StatusCode> {
    let auth = parse(headers)?;
    let token = auth.token.as_deref().ok_or(StatusCode::UNAUTHORIZED)?;
    let mut copies = headers.get_all("x-mediabrowser-token").iter();
    if copies
        .next()
        .is_some_and(|v| v.as_bytes() != token.as_bytes())
        || copies.next().is_some()
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(auth)
}

pub(super) async fn application_id(
    pool: &PgPool,
    master: Option<&MasterKey>,
    headers: &HeaderMap,
) -> ApiResult<Option<i64>> {
    let auth = integration(headers)?;
    let Some(master) = master else {
        return Ok(None);
    };
    let token = auth.token.as_deref().ok_or(StatusCode::UNAUTHORIZED)?;
    api_keys::authenticated_id(pool, master, token)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

fn parse_credentials(value: &str) -> Option<Authorization> {
    let (scheme, mut rest) = value.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("MediaBrowser") {
        return None;
    }
    let mut auth = Authorization::default();
    let mut seen = HashSet::new();
    loop {
        let (key, input) = rest.split_once('=')?;
        let key = key.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        // Jellyfin keys are case-sensitive. Reject case variants in the same
        // request to avoid ambiguous credentials across HTTP intermediaries.
        if !seen.insert(key.to_ascii_lowercase()) {
            return None;
        }
        let (value, tail) = quoted_value(input.trim_start())?;
        match key {
            "Client" => auth.client = Some(value),
            "Version" => auth.version = Some(value),
            "Device" => auth.device = Some(value),
            "DeviceId" => auth.device_id = Some(value),
            "Token" if value.trim().is_empty() => return None,
            "Token" => auth.token = Some(value),
            _ => {}
        }
        if tail.is_empty() {
            return Some(auth);
        }
        rest = tail.trim_start().strip_prefix(',')?;
    }
}

// Consume HTTP quoted pairs (RFC 9110 §5.6.4) before decoding URL escapes.
fn quoted_value(input: &str) -> Option<(String, &str)> {
    let mut chars = input.strip_prefix('"')?.chars();
    let mut raw = String::new();
    loop {
        match chars.next()? {
            '"' => break,
            '\\' => raw.push(chars.next()?),
            c => raw.push(c),
        }
    }
    // percent_decode_str would otherwise pass malformed escapes through.
    for escaped in raw.split('%').skip(1) {
        let digits = escaped.as_bytes().first_chunk::<2>()?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
    }
    let decoded = match percent_decode_str(&raw).decode_utf8().ok()? {
        Cow::Borrowed(_) => raw,
        Cow::Owned(decoded) => decoded,
    };
    if decoded.chars().any(char::is_control) {
        return None;
    }
    Some((decoded, chars.as_str()))
}

#[cfg(test)]
mod tests {
    // Jellyfin OpenAPI 12.4.0, CustomAuthentication, and the maintainer's
    // MediaBrowser scheme documented in https://github.com/jellyfin/jellyfin/pull/13306
    // and https://gist.github.com/nielsvanvelzen/ea047d9028f676185832e51ffaf12a6f.
    // GMS additionally rejects ambiguous or malformed credentials with 401.
    use super::*;
    use axum::http::HeaderValue;

    fn with_header(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn absence_of_authorization_does_not_read_legacy_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("X-Emby-Token", HeaderValue::from_static("example"));
        let auth = parse(&headers).unwrap();
        assert!(auth.token.is_none());
        assert!(auth.client.is_none());
        assert!(auth.version.is_none());
        assert!(auth.device.is_none());
        assert!(auth.device_id.is_none());
    }

    #[test]
    fn a_quoted_token_is_sufficient() {
        let auth = parse(&with_header(r#"MediaBrowser Token="example""#)).unwrap();
        assert_eq!(auth.token.as_deref(), Some("example"));
        assert!(auth.device_id.is_none());
    }

    #[test]
    fn client_metadata_without_token_decodes_utf8_and_delimiters_once() {
        let auth = parse(&with_header(
            r#"MediaBrowser DeviceId="box+1%2B%2520", Version="1.2", Client="Example TV", Device="Caf%C3%A9%2C%20%22West%22""#,
        )).unwrap();
        assert_eq!(auth.client.as_deref(), Some("Example TV"));
        assert_eq!(auth.version.as_deref(), Some("1.2"));
        assert_eq!(auth.device.as_deref(), Some("Café, \"West\""));
        assert_eq!(auth.device_id.as_deref(), Some("box+1+%20"));
        assert!(auth.token.is_none());
    }

    #[test]
    fn quoted_delimiters_and_unknown_keys_cannot_inject_parameters() {
        let auth = parse(&with_header(
            r#"MediaBrowser deviceid="ignored",Other2="x, Token=\"example\"",Device="A=B, C",Token="actual""#,
        )).unwrap();
        assert_eq!(auth.device.as_deref(), Some("A=B, C"));
        assert_eq!(auth.token.as_deref(), Some("actual"));
        assert!(auth.device_id.is_none());
    }

    #[test]
    fn duplicate_authorization_headers_are_rejected() {
        let mut headers = with_header(r#"MediaBrowser Token="a""#);
        headers.append(
            AUTHORIZATION,
            HeaderValue::from_static(r#"MediaBrowser Token="b""#),
        );
        assert!(matches!(parse(&headers), Err(StatusCode::UNAUTHORIZED)));
    }

    #[test]
    fn invalid_or_ambiguous_authorization_is_unauthorized() {
        for value in [
            "",
            "MediaBrowser",
            r#"Bearer example"#,
            r#"Emby Token="example""#,
            r#"MediaBrowser Token="""#,
            r#"MediaBrowser Token="%20""#,
            r#"MediaBrowser Token=example"#,
            r#"MediaBrowser Token="example"#,
            r#"MediaBrowser Token="example" trailing"#,
            r#"MediaBrowser Token="one", Token="two""#,
            r#"MediaBrowser Token="one", token="two""#,
            r#"MediaBrowser DeviceId="same",DeviceId="same""#,
            r#"MediaBrowser Token="example","#,
            r#"MediaBrowser Token="example",, Device="TV""#,
            r#"MediaBrowser ="missing-key""#,
            r#"MediaBrowser Bad-Key="value""#,
            r#"MediaBrowser Device="%""#,
            r#"MediaBrowser Device="%f""#,
            r#"MediaBrowser Device="%z2""#,
            r#"MediaBrowser Device="%ff""#,
            r#"MediaBrowser Device="%00""#,
            r#"MediaBrowser Device="%0D%0A""#,
        ] {
            assert!(
                matches!(parse(&with_header(value)), Err(StatusCode::UNAUTHORIZED)),
                "{value}"
            );
        }
    }
}
