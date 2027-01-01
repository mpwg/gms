// SPDX-License-Identifier: AGPL-3.0-or-later

use openidconnect::{
    AccessTokenHash, AsyncHttpClient, AuthorizationCode, ClientId, ClientSecret, CsrfToken,
    EndpointMaybeSet, EndpointNotSet, EndpointSet, IssuerUrl, Nonce, OAuth2TokenResponse,
    PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, TokenResponse,
    core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata},
};
use url::Url;

pub(super) struct Settings {
    pub(super) issuer: String,
    pub(super) client_id: String,
    pub(super) client_secret: String,
    pub(super) redirect_uri: String,
}

pub(super) type DiscoveredClient = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointSet,
    EndpointMaybeSet,
>;

pub(super) struct Pending {
    client: DiscoveredClient,
    nonce: Nonce,
    verifier: PkceCodeVerifier,
}

pub(super) struct Start {
    pub(super) url: Url,
    pub(super) state: String,
    pub(super) pending: Pending,
}

pub(super) struct Principal {
    pub(super) issuer: String,
    pub(super) subject: String,
}

pub(super) async fn discover<C>(settings: &Settings, http: &C) -> Result<DiscoveredClient, ()>
where
    C: for<'a> AsyncHttpClient<'a> + Sync,
{
    let issuer = IssuerUrl::new(settings.issuer.clone()).map_err(|_| ())?;
    let metadata = CoreProviderMetadata::discover_async(issuer, http)
        .await
        .map_err(|_| ())?;
    if metadata.jwks().keys().is_empty() {
        return Err(());
    }
    let token = metadata.token_endpoint().ok_or(())?.clone();
    for endpoint in [metadata.authorization_endpoint().url(), token.url()] {
        if endpoint.scheme() != "https"
            || endpoint.origin() != metadata.issuer().url().origin()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(());
        }
    }

    let client = CoreClient::from_provider_metadata(
        metadata,
        ClientId::new(settings.client_id.clone()),
        Some(ClientSecret::new(settings.client_secret.clone())),
    )
    .set_token_uri(token)
    .set_redirect_uri(RedirectUrl::new(settings.redirect_uri.clone()).map_err(|_| ())?);
    Ok(client)
}

pub(super) async fn begin<C>(settings: &Settings, http: &C) -> Result<Start, ()>
where
    C: for<'a> AsyncHttpClient<'a> + Sync,
{
    let client = discover(settings, http).await?;
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (url, state, nonce) = client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .set_pkce_challenge(challenge)
        .url();
    Ok(Start {
        url,
        state: state.into_secret(),
        pending: Pending {
            client,
            nonce,
            verifier,
        },
    })
}

pub(super) async fn finish<C>(pending: Pending, code: String, http: &C) -> Result<Principal, ()>
where
    C: for<'a> AsyncHttpClient<'a> + Sync,
{
    let tokens = pending
        .client
        .exchange_code(AuthorizationCode::new(code))
        .set_pkce_verifier(pending.verifier)
        .request_async(http)
        .await
        .map_err(|_| ())?;
    let id_token = tokens.id_token().ok_or(())?;
    let verifier = pending.client.id_token_verifier();
    let claims = id_token.claims(&verifier, &pending.nonce).map_err(|_| ())?;
    if claims
        .authorized_party()
        .is_some_and(|party| party != pending.client.client_id())
    {
        return Err(());
    }
    if let Some(expected) = claims.access_token_hash() {
        let actual = AccessTokenHash::from_token(
            tokens.access_token(),
            id_token.signing_alg().map_err(|_| ())?,
            id_token.signing_key(&verifier).map_err(|_| ())?,
        )
        .map_err(|_| ())?;
        if &actual != expected {
            return Err(());
        }
    }

    Ok(Principal {
        issuer: claims.issuer().as_str().to_owned(),
        subject: claims.subject().as_str().to_owned(),
    })
}

#[cfg(test)]
pub(in crate::oidc) mod tests;
