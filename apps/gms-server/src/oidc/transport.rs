// SPDX-License-Identifier: AGPL-3.0-or-later

//! HTTPS requests for discovery, signing keys and the token exchange.

use std::{io, pin::Pin, time::Duration};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response,
    body::{Body, Bytes},
    header::{AUTHORIZATION, HOST},
};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioTimer},
};
use openidconnect::{AsyncHttpClient, HttpRequest, HttpResponse};
use rustls::{ClientConfig, RootCertStore, version::TLS13};
use tokio::time::timeout;
use url::{Position, Url};

const REQUEST_TIME: Duration = Duration::from_secs(10);
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub(super) struct Transport {
    #[cfg(test)]
    pub(super) fixture: Option<super::provider::tests::TestProvider>,
    authority: String,
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

impl Transport {
    pub(super) fn new(issuer: &Url) -> Result<Self, &'static str> {
        if issuer.scheme() != "https"
            || !issuer.has_host()
            || !issuer.username().is_empty()
            || issuer.password().is_some()
        {
            return Err("Invalid OIDC issuer");
        }

        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = ClientConfig::builder_with_provider(rustls_pure::provider().into())
            .with_protocol_versions(&[&TLS13])
            .map_err(|_| "Cannot configure TLS for OIDC")?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let https = HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_only()
            .enable_http1()
            .build();
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .build(https);
        Ok(Self {
            #[cfg(test)]
            fixture: None,
            authority: issuer[Position::BeforeHost..Position::AfterPort].to_owned(),
            client,
        })
    }

    fn prepare(&self, mut request: HttpRequest) -> io::Result<Request<Full<Bytes>>> {
        // Compare the entire authority Hyper will dial, including any userinfo.
        // Url omits the default HTTPS port when serializing the issuer.
        let uri = request.uri();
        let authority = uri.authority().ok_or(io::ErrorKind::InvalidInput)?.as_str();
        let authority = authority.strip_suffix(":443").unwrap_or(authority);
        if uri.scheme_str() != Some("https")
            || !authority.eq_ignore_ascii_case(&self.authority)
            || !matches!(*request.method(), Method::GET | Method::POST)
            || request.body().len() > MAX_BYTES
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // Let Hyper derive Host from the checked URI.
        request.headers_mut().remove(HOST);
        if let Some(value) = request.headers_mut().get_mut(AUTHORIZATION) {
            value.set_sensitive(true);
        }
        Ok(request.map(Full::from))
    }
}

impl<'a> AsyncHttpClient<'a> for Transport {
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<HttpResponse>> + Send + 'a>>;

    fn call(&'a self, request: HttpRequest) -> Self::Future {
        #[cfg(test)]
        if let Some(provider) = &self.fixture {
            return Box::pin(provider.call(request));
        }
        Box::pin(async move {
            let request = self.prepare(request)?;
            receive(self.client.request(request)).await
        })
    }
}

async fn receive<B, E>(
    pending: impl Future<Output = Result<Response<B>, E>>,
) -> io::Result<HttpResponse>
where
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    timeout(REQUEST_TIME, async {
        let response = pending
            .await
            .map_err(|_| io::Error::other("OIDC request failed"))?;
        if response.status().is_redirection() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let (parts, body) = response.into_parts();
        let data = Limited::new(body, MAX_BYTES)
            .collect()
            .await
            .map_err(|_| io::ErrorKind::InvalidData)?;
        Ok(Response::from_parts(parts, data.to_bytes().to_vec()))
    })
    .await
    .map_err(|_| io::ErrorKind::TimedOut)?
}

#[cfg(test)]
mod tests {
    use std::future::ready;

    use futures_util::stream;
    use http_body_util::StreamBody;
    use hyper::{
        StatusCode,
        body::Frame,
        header::{CONTENT_TYPE, LOCATION},
    };
    use tokio::time::sleep;

    use super::*;

    fn transport(issuer: &str) -> Transport {
        Transport::new(&Url::parse(issuer).unwrap()).unwrap()
    }

    #[test]
    fn rejects_insecure_issuers_and_embedded_credentials() {
        for issuer in [
            "http://login.example/realm",
            "https://user@login.example/realm",
            "https://:password@login.example/realm",
        ] {
            assert!(
                Transport::new(&Url::parse(issuer).unwrap()).is_err(),
                "{issuer}"
            );
        }
    }

    #[test]
    fn refuses_requests_outside_the_issuer_origin() {
        let transport = transport("https://login.example:8443/realm");
        for uri in [
            "/relative",
            "http://login.example:8443/keys",
            "https://login.example/keys",
            "https://login.example:8444/keys",
            "https://login.example.other.example:8443/token",
            "https://user:password@login.example:8443/token",
        ] {
            let request = Request::post(uri).body(Vec::new()).unwrap();
            assert!(transport.prepare(request).is_err(), "{uri}");
        }
    }

    #[test]
    fn only_accepts_get_and_post() {
        let transport = transport("https://login.example");
        let request = Request::delete("https://login.example/token")
            .body(Vec::new())
            .unwrap();
        assert!(transport.prepare(request).is_err());
    }

    #[test]
    fn refuses_oversized_token_requests_before_dispatch() {
        let transport = transport("https://login.example");
        let request = Request::post("https://login.example/token")
            .body(vec![b'a'; 1_048_577])
            .unwrap();
        assert!(transport.prepare(request).is_err());
    }

    #[tokio::test]
    async fn keeps_oidc_parameters_and_drops_host_overrides() {
        let transport = transport("https://login.example/realm");
        let request = Request::get("https://login.example:443/keys")
            .body(Vec::new())
            .unwrap();
        assert!(transport.prepare(request).is_ok());
        let request = Request::post("https://login.example/token?realm=one")
            .header(HOST, "other.example")
            .header(AUTHORIZATION, "Basic c3ludGhldGlj")
            .body(b"code=example".to_vec())
            .unwrap();
        let prepared = transport.prepare(request).unwrap();
        assert!(!prepared.headers().contains_key(HOST));
        assert!(prepared.headers()[AUTHORIZATION].is_sensitive());
        assert_eq!(prepared.uri().query(), Some("realm=one"));
        assert_eq!(
            prepared.into_body().collect().await.unwrap().to_bytes(),
            "code=example"
        );
    }

    #[tokio::test]
    async fn refuses_redirects_even_to_the_same_origin() {
        let response = Response::builder()
            .status(StatusCode::TEMPORARY_REDIRECT)
            .header(LOCATION, "/other")
            .body(Full::<Bytes>::default())
            .unwrap();
        assert!(receive(ready(Ok::<_, ()>(response))).await.is_err());
    }

    #[tokio::test]
    async fn caps_the_complete_body_including_chunked_responses() {
        for length in [1_048_576, 1_048_577] {
            let chunks = stream::iter([
                Ok::<_, io::Error>(Frame::data(Bytes::from(vec![b'a'; 524_288]))),
                Ok(Frame::data(Bytes::from(vec![b'b'; length - 524_288]))),
            ]);
            let response = Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .header(CONTENT_TYPE, "application/json")
                .body(StreamBody::new(chunks))
                .unwrap();
            let received = receive(ready(Ok::<_, ()>(response))).await;
            if length == 1_048_576 {
                let response = received.unwrap();
                assert_eq!(response.status(), StatusCode::BAD_REQUEST);
                assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
                assert_eq!(response.body().len(), length);
            } else {
                assert!(received.is_err());
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn request_and_read_share_one_ten_second_deadline() {
        for (request_time, read_time) in [(6, 3), (6, 5), (11, 0), (0, 11)] {
            let result = receive(async {
                sleep(Duration::from_secs(request_time)).await;
                let data = stream::once(async {
                    sleep(Duration::from_secs(read_time)).await;
                    Ok::<_, io::Error>(Frame::data(Bytes::from_static(b"{}")))
                });
                Ok::<_, ()>(Response::new(StreamBody::new(data)))
            })
            .await;
            if request_time + read_time < 10 {
                assert_eq!(result.unwrap().body(), b"{}");
            } else {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
            }
        }
    }
}
