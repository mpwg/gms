// SPDX-License-Identifier: AGPL-3.0-or-later

//! OpenID Connect Core 1.0 §§3.1, 5.7, Discovery 1.0 §4 and RFC 9700 §2.1.1.
//! Synthetic provider responses exercise the code flow without network access.

use std::{
    collections::HashMap,
    future::{Ready, ready},
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use base64ct::{Base64, Encoding};
use chrono::{Duration, Utc};
use ed25519_dalek::{SigningKey, pkcs8::EncodePrivateKey};
use openidconnect::{
    AccessToken, AsyncHttpClient, Audience, ClientId, EmptyAdditionalClaims, EndUserEmail,
    HttpRequest, HttpResponse, IssuerUrl, Nonce, PkceCodeChallenge, PkceCodeVerifier,
    PrivateSigningKey, StandardClaims, SubjectIdentifier,
    core::{CoreEdDsaPrivateSigningKey, CoreIdToken, CoreIdTokenClaims, CoreJwsSigningAlgorithm},
    http,
};
use serde_json::{Value, json};
use url::Url;

use super::{Principal, Settings, Start, begin, finish};

const ISSUER: &str = "https://login.example/realm";
const REDIRECT: &str = "https://media.example/oidc/callback";

pub(in crate::oidc) fn settings() -> Settings {
    Settings {
        issuer: ISSUER.into(),
        client_id: "media".into(),
        client_secret: "test-secret".into(),
        redirect_uri: REDIRECT.into(),
    }
}

struct Grant {
    challenge: String,
    redirect_uri: String,
    tokens: Value,
}

#[derive(Clone)]
pub(in crate::oidc) struct TestProvider {
    offline: Arc<AtomicBool>,
    key: Arc<CoreEdDsaPrivateSigningKey>,
    grants: Arc<Mutex<HashMap<String, Grant>>>,
    document: Value,
}

impl TestProvider {
    pub(in crate::oidc) fn new() -> Self {
        Self {
            offline: Arc::default(),
            key: Arc::new(signing_key()),
            grants: Arc::default(),
            document: metadata(),
        }
    }

    pub(in crate::oidc) fn disconnect(&self) {
        self.offline.store(true, Ordering::Relaxed);
    }

    pub(in crate::oidc) fn authorize(&self, url: &Url, subject: &str) -> String {
        self.issue(url, tokens(&self.key, claims(url, subject), Some("access")))
    }

    pub(in crate::oidc) fn authorize_with_email(
        &self,
        url: &Url,
        subject: &str,
        email: &str,
    ) -> String {
        let claims = claims(url, subject).set_email(Some(EndUserEmail::new(email.into())));
        self.issue(url, tokens(&self.key, claims, Some("access")))
    }

    fn issue(&self, url: &Url, tokens: Value) -> String {
        let query: HashMap<_, _> = url.query_pairs().collect();
        let grant = Grant {
            challenge: query["code_challenge"].to_string(),
            redirect_uri: query["redirect_uri"].to_string(),
            tokens,
        };
        let code = uuid::Uuid::new_v4().simple().to_string();
        self.grants.lock().unwrap().insert(code.clone(), grant);
        code
    }

    fn redeem(&self, request: &HttpRequest) -> io::Result<HttpResponse> {
        assert_eq!(
            request.headers()["authorization"],
            format!("Basic {}", Base64::encode_string(b"media:test-secret"))
        );
        let form: HashMap<_, _> = url::form_urlencoded::parse(request.body()).collect();
        assert_eq!(form["grant_type"], "authorization_code");
        let grant = self
            .grants
            .lock()
            .unwrap()
            .remove(form["code"].as_ref())
            .ok_or_else(|| io::Error::other("unknown code"))?;
        let verifier = PkceCodeVerifier::new(form["code_verifier"].to_string());
        let challenge = PkceCodeChallenge::from_code_verifier_sha256(&verifier);
        if challenge.as_str() != grant.challenge || form["redirect_uri"] != grant.redirect_uri {
            return Err(io::Error::other("grant mismatch"));
        }
        response(grant.tokens)
    }

    async fn signed_flow(&self) -> (Start, CoreIdTokenClaims) {
        let flow = begin(&settings(), self).await.unwrap();
        let claims = claims(&flow.url, "Account-42");
        (flow, claims)
    }

    async fn exchange(&self, flow: Start, tokens: Value) -> Result<Principal, ()> {
        let code = self.issue(&flow.url, tokens);
        finish(flow.pending, code, self).await
    }
}

impl<'a> AsyncHttpClient<'a> for TestProvider {
    type Error = io::Error;
    type Future = Ready<io::Result<HttpResponse>>;

    fn call(&'a self, request: HttpRequest) -> Self::Future {
        if self.offline.load(Ordering::Relaxed) {
            return ready(Err(io::ErrorKind::ConnectionRefused.into()));
        }
        ready(
            match (request.method(), request.uri().to_string().as_str()) {
                (
                    &http::Method::GET,
                    "https://login.example/realm/.well-known/openid-configuration",
                ) => response(self.document.clone()),
                (&http::Method::GET, "https://login.example/keys") => {
                    response(json!({"keys": [self.key.as_verification_key()]}))
                }
                (&http::Method::GET, "https://login.example/no-keys") => {
                    response(json!({"keys": []}))
                }
                (&http::Method::POST, "https://login.example/token") => self.redeem(&request),
                _ => panic!("unexpected provider request"),
            },
        )
    }
}

#[tokio::test]
async fn overlapping_logins_complete_in_reverse_order_with_their_own_identity() {
    let http = TestProvider::new();
    let first = begin(&settings(), &http).await.unwrap();
    let second = begin(&settings(), &http).await.unwrap();
    let a = http.authorize(&first.url, "user-a");
    let b = http.authorize_with_email(&second.url, "user-b", "name@example.org");
    assert_eq!(
        finish(second.pending, b, &http).await.unwrap().subject,
        "user-b"
    );
    assert_eq!(
        finish(first.pending, a, &http).await.unwrap().subject,
        "user-a"
    );
}

fn metadata() -> Value {
    json!({
        "issuer": ISSUER,
        "authorization_endpoint": "https://login.example/authorize",
        "token_endpoint": "https://login.example/token",
        "jwks_uri": "https://login.example/keys",
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["EdDSA", "RS256"],
        "code_challenge_methods_supported": ["S256"]
    })
}

fn response(body: Value) -> io::Result<HttpResponse> {
    Ok(http::Response::builder()
        .header("Content-Type", "application/json")
        .body(serde_json::to_vec(&body)?)
        .unwrap())
}

async fn start(document: Value) -> Result<Start, ()> {
    begin(
        &settings(),
        &TestProvider {
            document,
            ..TestProvider::new()
        },
    )
    .await
}

#[tokio::test]
async fn each_code_request_has_fresh_state_nonce_and_s256_challenge() {
    let a = start(metadata()).await.unwrap();
    let b = start(metadata()).await.unwrap();
    assert_eq!(
        a.url.origin().ascii_serialization(),
        "https://login.example"
    );
    assert_eq!(a.url.path(), "/authorize");
    let query: HashMap<_, _> = a.url.query_pairs().collect();
    let other: HashMap<_, _> = b.url.query_pairs().collect();
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["client_id"], "media");
    assert_eq!(query["redirect_uri"], REDIRECT);
    assert_eq!(query["scope"], "openid");
    assert_eq!(query["state"], a.state);
    assert_eq!(query["code_challenge_method"], "S256");
    for key in ["state", "nonce", "code_challenge"] {
        assert!(!query[key].is_empty());
        assert_ne!(query[key], other[key], "{key}");
    }
    assert!(!query.contains_key("code_verifier"));
    assert!(!query.contains_key("client_secret"));
}

#[tokio::test]
async fn discovery_requires_exact_issuer_and_a_token_endpoint() {
    for (field, invalid) in [
        ("issuer", json!("https://login.example/realm/")),
        ("issuer", json!("https://LOGIN.example/realm")),
        ("token_endpoint", Value::Null),
        ("jwks_uri", json!("https://login.example/no-keys")),
    ] {
        let mut document = metadata();
        document[field] = invalid;
        assert!(start(document).await.is_err(), "{field}");
    }
}

#[tokio::test]
async fn discovery_cannot_redirect_a_browser_or_credentials_outside_the_issuer_origin() {
    for field in ["authorization_endpoint", "token_endpoint"] {
        for endpoint in [
            "http://login.example/path",
            "https://other.example/path",
            "https://login.example:444/path",
            "https://user@login.example/path",
            "https://:password@login.example/path",
            "https://login.example/path#fragment",
        ] {
            let mut document = metadata();
            document[field] = json!(endpoint);
            assert!(start(document).await.is_err(), "{field} {endpoint}");
        }
    }
}

fn signing_key() -> CoreEdDsaPrivateSigningKey {
    let mut seed = zeroize::Zeroizing::new([0_u8; 32]);
    rustls_pure::provider()
        .secure_random
        .fill(seed.as_mut())
        .unwrap();
    let pem = SigningKey::from_bytes(&seed)
        .to_pkcs8_pem(Default::default())
        .unwrap();
    CoreEdDsaPrivateSigningKey::from_ed25519_pem(&pem, None).unwrap()
}

fn claims(url: &Url, subject: &str) -> CoreIdTokenClaims {
    let nonce = url
        .query_pairs()
        .find(|(k, _)| k == "nonce")
        .unwrap()
        .1
        .into_owned();
    let now = Utc::now();
    CoreIdTokenClaims::new(
        IssuerUrl::new(ISSUER.into()).unwrap(),
        vec![Audience::new("media".into())],
        now + Duration::minutes(5),
        now,
        StandardClaims::new(SubjectIdentifier::new(subject.into())),
        EmptyAdditionalClaims {},
    )
    .set_nonce(Some(Nonce::new(nonce)))
}

fn tokens(
    key: &CoreEdDsaPrivateSigningKey,
    claims: CoreIdTokenClaims,
    bound: Option<&str>,
) -> Value {
    let access = bound.map(|value| AccessToken::new(value.into()));
    let id_token = CoreIdToken::new(
        claims,
        key,
        CoreJwsSigningAlgorithm::EdDsa,
        access.as_ref(),
        None,
    )
    .unwrap();
    json!({"access_token": "access", "token_type": "Bearer", "id_token": id_token})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_verified_issuer_and_subject_identify_the_account() {
    let http = TestProvider::new();
    for (email, bound) in [
        ("one@example.org", Some("access")),
        ("two@example.org", None),
    ] {
        let (flow, claims) = http.signed_flow().await;
        let claims = claims
            .set_email(Some(EndUserEmail::new(email.into())))
            .set_authorized_party(Some(ClientId::new("media".into())));
        let account = http
            .exchange(flow, tokens(&http.key, claims, bound))
            .await
            .unwrap();
        assert_eq!(account.issuer, ISSUER);
        assert_eq!(account.subject, "Account-42");
    }
}

#[tokio::test]
async fn rejects_an_invalid_or_missing_nonce_even_with_a_valid_signature() {
    let http = TestProvider::new();
    for nonce in [None, Some(Nonce::new("other-session".into()))] {
        let (flow, claims) = http.signed_flow().await;
        assert!(
            http.exchange(flow, tokens(&http.key, claims.set_nonce(nonce), None))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn requires_a_signed_id_token_from_the_discovered_key() {
    let http = TestProvider::new();
    let (flow, _) = http.signed_flow().await;
    let access_only = json!({"access_token": "access", "token_type": "Bearer"});
    assert!(http.exchange(flow, access_only).await.is_err());
    let (flow, claims) = http.signed_flow().await;
    assert!(
        http.exchange(flow, tokens(&signing_key(), claims, None))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn signed_tokens_must_be_current_and_intended_for_this_client_and_issuer() {
    let http = TestProvider::new();
    let (flow, claims) = http.signed_flow().await;
    let expired = claims.set_expiration(Utc::now() - Duration::minutes(1));
    assert!(
        http.exchange(flow, tokens(&http.key, expired, None))
            .await
            .is_err()
    );

    let (flow, claims) = http.signed_flow().await;
    let other_issuer = claims.set_issuer(IssuerUrl::new(format!("{ISSUER}/")).unwrap());
    assert!(
        http.exchange(flow, tokens(&http.key, other_issuer, None))
            .await
            .is_err()
    );

    for audiences in [vec!["other"], vec!["media", "other"]] {
        let (flow, claims) = http.signed_flow().await;
        let other_audience = claims.set_audiences(
            audiences
                .into_iter()
                .map(|name| Audience::new(name.into()))
                .collect(),
        );
        assert!(
            http.exchange(flow, tokens(&http.key, other_audience, None))
                .await
                .is_err()
        );
    }

    let (flow, claims) = http.signed_flow().await;
    let other_party = claims.set_authorized_party(Some(ClientId::new("other".into())));
    assert!(
        http.exchange(flow, tokens(&http.key, other_party, None))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn rejects_an_access_token_that_does_not_match_the_signed_hash() {
    let http = TestProvider::new();
    let (flow, claims) = http.signed_flow().await;
    assert!(
        http.exchange(flow, tokens(&http.key, claims, Some("different-access")))
            .await
            .is_err()
    );
}
