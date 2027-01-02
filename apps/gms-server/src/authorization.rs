// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jellyfin 12.4 MediaBrowser credentials and client metadata.

use std::{borrow::Cow, collections::HashSet};

use crate::ApiResult;
use axum::http::{HeaderMap, StatusCode, Uri, header::AUTHORIZATION};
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
    credentials(headers, None)
}

fn credentials(
    headers: &HeaderMap,
    query_token: Option<String>,
) -> Result<Authorization, StatusCode> {
    let auth = Authorization {
        token: query_token,
        ..Authorization::default()
    };
    let mut values = headers.get_all(AUTHORIZATION).into_iter();
    let Some(header) = values.next() else {
        return Ok(auth);
    };
    if values.next().is_some() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let value = header.to_str().map_err(|_| StatusCode::UNAUTHORIZED)?;
    parse_credentials(value, auth).ok_or(StatusCode::UNAUTHORIZED)
}

pub(crate) enum Media {
    Image,
    Video,
}

/// Plezy sends the session token in media URLs. Only media byte handlers
/// opt in. Legacy headers can confirm a token but never supply one.
pub(crate) fn media(
    headers: &HeaderMap,
    uri: &Uri,
    kind: Media,
) -> Result<Authorization, StatusCode> {
    let expected = match kind {
        Media::Image => "api_key",
        Media::Video => "ApiKey",
    };
    let mut query_token = None;
    let mut device_in_query = false;
    for (name, value) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if matches!(name.as_ref(), "deviceId" | "DeviceId") && !value.is_empty() {
            device_in_query = true;
        }
        if !name.eq_ignore_ascii_case("api_key") && !name.eq_ignore_ascii_case("ApiKey") {
            continue;
        }
        if name != expected
            || query_token.is_some()
            || value.len() != 64
            || !value.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(StatusCode::UNAUTHORIZED);
        }
        query_token = Some(value.into_owned());
    }
    // The video handler checks the query device against the resolved login.
    // A header device is checked by the session store.
    let require_device = matches!(kind, Media::Video) && query_token.is_some() && !device_in_query;
    let auth = credentials(headers, query_token)?;
    if require_device && auth.device_id.is_none() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let token = auth.token.as_deref().ok_or(StatusCode::UNAUTHORIZED)?;
    check_copy(headers, "x-emby-token", token)?;
    check_copy(headers, "x-mediabrowser-token", token)?;
    Ok(auth)
}

/// The built-in manager integrations duplicate the same token. Reject
/// conflicting credentials before either credential can be used.
pub(crate) fn integration(headers: &HeaderMap) -> Result<Authorization, StatusCode> {
    let auth = parse(headers)?;
    let token = auth.token.as_deref().ok_or(StatusCode::UNAUTHORIZED)?;
    check_copy(headers, "x-mediabrowser-token", token)?;
    Ok(auth)
}

fn check_copy(headers: &HeaderMap, name: &str, token: &str) -> Result<(), StatusCode> {
    let mut copies = headers.get_all(name).iter();
    if copies
        .next()
        .is_some_and(|v| v.as_bytes() != token.as_bytes())
        || copies.next().is_some()
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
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

fn parse_credentials(value: &str, mut auth: Authorization) -> Option<Authorization> {
    let (scheme, mut rest) = value.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("MediaBrowser") {
        return None;
    }
    let has_query_token = auth.token.is_some();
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
            "Token"
                if value.trim().is_empty() || auth.token.as_ref().is_some_and(|t| t != &value) =>
            {
                return None;
            }
            "Token" => auth.token = Some(value),
            _ if has_query_token
                && (key.eq_ignore_ascii_case("Token") || key.eq_ignore_ascii_case("DeviceId")) =>
            {
                return None;
            }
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
