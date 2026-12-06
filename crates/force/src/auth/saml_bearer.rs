//! OAuth 2.0 SAML Bearer Assertion flow ([RFC 7522]).
//!
//! Exchanges a signed SAML 2.0 assertion from the caller's identity provider
//! for a Salesforce access token at `/services/oauth2/token`, with
//! `grant_type=urn:ietf:params:oauth:grant-type:saml2-bearer`. Salesforce
//! never issues a refresh token in this flow, so a refresh asks the
//! [`SamlAssertionProvider`] for a fresh assertion and exchanges it again.
//!
//! This crate does not build or sign assertions: the caller's IdP or signing
//! code does. Pass the assertion as XML (it is base64url-encoded here) or
//! already base64url-encoded.
//!
//! Requires the `saml_bearer` feature.
//!
//! # Example
//!
//! ```no_run
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use force::auth::{SamlAssertion, SamlBearerFlow};
//! use force::client::ForceClientBuilder;
//!
//! // A provider is called for every token request. Return a freshly signed
//! // assertion each time: assertions are short-lived and usually single-use.
//! let flow = SamlBearerFlow::from_fn_production(|| async {
//!     let xml = std::fs::read_to_string("assertion.xml")?;
//!     Ok(SamlAssertion::xml(xml))
//! });
//!
//! let client = ForceClientBuilder::new().authenticate(flow).build().await?;
//! # Ok(())
//! # }
//! ```
//!
//! [RFC 7522]: https://www.rfc-editor.org/rfc/rfc7522

use crate::auth::authenticator::Authenticator;
use crate::auth::token::{AccessToken, TokenResponse};
use crate::error::{AuthenticationError, ForceError, HttpError, Result};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

/// RFC 7522 grant type.
const SAML2_BEARER_GRANT: &str = "urn:ietf:params:oauth:grant-type:saml2-bearer";

/// Largest assertion accepted, encoded or not (1 MiB).
const MAX_ASSERTION_BYTES: usize = 1024 * 1024;

/// A signed SAML 2.0 assertion, ready for the token exchange.
///
/// The value is kept base64url-encoded without padding, as RFC 7522 requires,
/// and is redacted from `Debug` output.
///
/// # Examples
///
/// ```
/// use force::auth::SamlAssertion;
///
/// let a = SamlAssertion::xml("<saml:Assertion>...</saml:Assertion>");
/// assert!(!a.encoded_value().contains('='));
/// assert!(format!("{a:?}").contains("REDACTED"));
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct SamlAssertion {
    encoded: String,
}

impl SamlAssertion {
    /// Wraps an assertion given as XML, base64url-encoding it.
    #[must_use]
    pub fn xml(xml: impl AsRef<str>) -> Self {
        Self {
            encoded: URL_SAFE_NO_PAD.encode(xml.as_ref().as_bytes()),
        }
    }

    /// Wraps an assertion that is already base64url-encoded.
    ///
    /// Trailing `=` padding is removed. Standard base64 (`+`, `/`) is
    /// converted to base64url.
    ///
    /// # Errors
    ///
    /// Returns [`AuthenticationError::InvalidCredentials`] if the value is
    /// empty or not valid base64.
    pub fn encoded(encoded: impl Into<String>) -> Result<Self> {
        let raw: String = encoded.into();
        let normalized: String = raw
            .trim()
            .trim_end_matches('=')
            .chars()
            .map(|c| match c {
                '+' => '-',
                '/' => '_',
                other => other,
            })
            .collect();
        if normalized.is_empty() || URL_SAFE_NO_PAD.decode(normalized.as_bytes()).is_err() {
            return Err(invalid_assertion("assertion is not valid base64url"));
        }
        Ok(Self {
            encoded: normalized,
        })
    }

    /// The base64url-encoded assertion, as sent in the `assertion` parameter.
    #[must_use]
    pub fn encoded_value(&self) -> &str {
        &self.encoded
    }

    /// Checks size limits before the assertion is sent.
    fn validate(&self) -> Result<()> {
        if self.encoded.is_empty() {
            return Err(invalid_assertion("assertion is empty"));
        }
        if self.encoded.len() > MAX_ASSERTION_BYTES {
            return Err(invalid_assertion("assertion is larger than 1 MiB"));
        }
        Ok(())
    }
}

impl fmt::Debug for SamlAssertion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SamlAssertion")
            .field("encoded", &"[REDACTED]")
            .finish()
    }
}

fn invalid_assertion(msg: &str) -> ForceError {
    ForceError::Authentication(AuthenticationError::InvalidCredentials(format!(
        "SAML assertion: {msg}"
    )))
}

/// Supplies SAML assertions for the token exchange.
///
/// Called once per token request, both on first authentication and on every
/// refresh. Implementations should return a newly signed assertion each time.
#[async_trait]
pub trait SamlAssertionProvider: Send + Sync {
    /// Returns an assertion for the next token request.
    ///
    /// # Errors
    ///
    /// Any error stops the token request and is returned to the caller.
    async fn assertion(&self) -> Result<SamlAssertion>;
}

/// Provider that always returns the same assertion.
///
/// Works only while that assertion is valid and only if the IdP allows
/// reuse; once Salesforce rejects it, every refresh fails with `invalid_grant`.
#[derive(Debug, Clone)]
struct StaticAssertion(SamlAssertion);

#[async_trait]
impl SamlAssertionProvider for StaticAssertion {
    async fn assertion(&self) -> Result<SamlAssertion> {
        Ok(self.0.clone())
    }
}

/// Provider backed by an async closure.
struct FnProvider<F>(F);

#[async_trait]
impl<F, Fut> SamlAssertionProvider for FnProvider<F>
where
    F: Fn() -> Fut + Send + Sync,
    Fut: Future<
            Output = std::result::Result<SamlAssertion, Box<dyn std::error::Error + Send + Sync>>,
        > + Send,
{
    async fn assertion(&self) -> Result<SamlAssertion> {
        (self.0)().await.map_err(|e| {
            ForceError::Authentication(AuthenticationError::TokenRequestFailed(format!(
                "SAML assertion provider failed: {e}"
            )))
        })
    }
}

/// OAuth 2.0 SAML Bearer Assertion flow authenticator.
///
/// Use with [`ForceClientBuilder::authenticate`](crate::client::ForceClientBuilder).
#[derive(Clone)]
pub struct SamlBearerFlow {
    provider: Arc<dyn SamlAssertionProvider>,
    token_url: String,
    http_client: reqwest::Client,
}

impl SamlBearerFlow {
    /// Creates a flow that asks `provider` for an assertion on every token request.
    pub fn new(
        provider: impl SamlAssertionProvider + 'static,
        token_url: impl Into<String>,
    ) -> Self {
        Self {
            provider: Arc::new(provider),
            token_url: token_url.into(),
            http_client: crate::auth::default_auth_http_client(),
        }
    }

    /// Creates a flow from an async closure that returns a fresh assertion.
    pub fn from_fn<F, Fut>(f: F, token_url: impl Into<String>) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<
                Output = std::result::Result<
                    SamlAssertion,
                    Box<dyn std::error::Error + Send + Sync>,
                >,
            > + Send
            + 'static,
    {
        Self::new(FnProvider(f), token_url)
    }

    /// [`from_fn`](Self::from_fn) against `login.salesforce.com`.
    pub fn from_fn_production<F, Fut>(f: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<
                Output = std::result::Result<
                    SamlAssertion,
                    Box<dyn std::error::Error + Send + Sync>,
                >,
            > + Send
            + 'static,
    {
        Self::from_fn(f, crate::auth::PRODUCTION_TOKEN_URL)
    }

    /// [`from_fn`](Self::from_fn) against `test.salesforce.com`.
    pub fn from_fn_sandbox<F, Fut>(f: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<
                Output = std::result::Result<
                    SamlAssertion,
                    Box<dyn std::error::Error + Send + Sync>,
                >,
            > + Send
            + 'static,
    {
        Self::from_fn(f, crate::auth::SANDBOX_TOKEN_URL)
    }

    /// Creates a flow that always sends `assertion`.
    ///
    /// Suits one-off scripts. Once the assertion expires or is consumed,
    /// token refreshes fail; use a provider for long-running clients.
    pub fn with_assertion(assertion: SamlAssertion, token_url: impl Into<String>) -> Self {
        Self::new(StaticAssertion(assertion), token_url)
    }

    /// Sets a custom HTTP client for token requests.
    #[must_use]
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.http_client = client;
        self
    }

    /// The token endpoint URL.
    #[must_use]
    pub fn token_url(&self) -> &str {
        &self.token_url
    }
}

impl fmt::Debug for SamlBearerFlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SamlBearerFlow")
            .field("provider", &"[assertion provider]")
            .field("token_url", &self.token_url)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl Authenticator for SamlBearerFlow {
    async fn authenticate(&self) -> Result<AccessToken> {
        let assertion = self.provider.assertion().await?;
        assertion.validate()?;

        let params = [
            ("grant_type", SAML2_BEARER_GRANT),
            ("assertion", assertion.encoded_value()),
        ];
        let response = self
            .http_client
            .post(&self.token_url)
            .form(&params)
            .send()
            .await
            .map_err(|e| ForceError::Http(HttpError::RequestFailed(e)))?;

        if !response.status().is_success() {
            return Err(crate::auth::handle_oauth_error(
                response,
                Some("SAML bearer assertion rejected"),
            )
            .await);
        }

        let bytes = crate::http::error::read_capped_body_bytes(response, 1024 * 1024).await?;
        let token_response = serde_json::from_slice::<TokenResponse>(&bytes)
            .map_err(crate::error::SerializationError::from)?;
        Ok(AccessToken::from_response(token_response))
    }

    async fn refresh(&self) -> Result<AccessToken> {
        // Salesforce issues no refresh token in this flow: exchange a fresh assertion.
        self.authenticate().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::must::Must;

    #[test]
    fn xml_is_base64url_without_padding() {
        let a = SamlAssertion::xml("<a>?>></a>");
        let v = a.encoded_value();
        assert!(
            !v.contains('=') && !v.contains('+') && !v.contains('/'),
            "{v}"
        );
        assert_eq!(URL_SAFE_NO_PAD.decode(v).must(), b"<a>?>></a>");
    }

    #[test]
    fn encoded_normalizes_standard_base64_and_padding() {
        let std_b64 = base64::engine::general_purpose::STANDARD.encode(b"<a>?>></a>");
        assert!(std_b64.contains('+') || std_b64.contains('/') || std_b64.ends_with('='));
        let a = SamlAssertion::encoded(format!(" {std_b64}\n")).must();
        assert_eq!(a, SamlAssertion::xml("<a>?>></a>"));
    }

    #[test]
    fn encoded_rejects_empty_and_garbage() {
        for bad in ["", "   ", "===", "not base64!", "a"] {
            assert!(SamlAssertion::encoded(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn validate_rejects_oversized() {
        let big = SamlAssertion::xml("x".repeat(MAX_ASSERTION_BYTES));
        assert!(big.validate().is_err());
        assert!(SamlAssertion::xml("<a/>").validate().is_ok());
    }

    #[test]
    fn debug_redacts_assertion() {
        let a = SamlAssertion::xml("secret-assertion");
        let flow = SamlBearerFlow::with_assertion(a.clone(), "https://x/token");
        for s in [format!("{a:?}"), format!("{flow:?}")] {
            assert!(!s.contains(a.encoded_value()), "{s}");
        }
        assert!(format!("{flow:?}").contains("https://x/token"));
    }

    proptest::proptest! {
        /// xml() and encoded() agree, and the encoding survives a round trip.
        #[test]
        fn prop_xml_round_trips(xml in ".{1,300}") {
            let a = SamlAssertion::xml(&xml);
            let b = SamlAssertion::encoded(a.encoded_value()).must();
            proptest::prop_assert_eq!(&a, &b);
            let decoded = URL_SAFE_NO_PAD.decode(a.encoded_value()).must();
            proptest::prop_assert_eq!(decoded, xml.as_bytes());
        }
    }

    #[cfg(feature = "mock")]
    mod integration {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wiremock::matchers::{body_string_contains, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        fn token_json(uri: &str, token: &str) -> serde_json::Value {
            serde_json::json!({
                "access_token": token,
                "instance_url": uri,
                "token_type": "Bearer",
                "issued_at": "1700000000000",
                "signature": "sig"
            })
        }

        #[tokio::test]
        async fn exchanges_assertion_for_token() {
            let server = MockServer::start().await;
            let a = SamlAssertion::xml("<saml:Assertion/>");
            Mock::given(method("POST"))
                .and(path("/services/oauth2/token"))
                .and(body_string_contains(
                    "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Asaml2-bearer",
                ))
                .and(body_string_contains(format!(
                    "assertion={}",
                    a.encoded_value()
                )))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(token_json(&server.uri(), "t1")),
                )
                .expect(1)
                .mount(&server)
                .await;

            let flow = SamlBearerFlow::with_assertion(
                a,
                format!("{}/services/oauth2/token", server.uri()),
            );
            let token = flow.authenticate().await.must();
            assert_eq!(token.as_str(), "t1");
        }

        #[tokio::test]
        async fn refresh_asks_provider_for_a_fresh_assertion() {
            let server = MockServer::start().await;
            for (n, tok) in [(1, "t1"), (2, "t2")] {
                let a = SamlAssertion::xml(format!("<assertion n='{n}'/>"));
                Mock::given(method("POST"))
                    .and(body_string_contains(format!(
                        "assertion={}",
                        a.encoded_value()
                    )))
                    .respond_with(
                        ResponseTemplate::new(200).set_body_json(token_json(&server.uri(), tok)),
                    )
                    .expect(1)
                    .mount(&server)
                    .await;
            }
            let calls = Arc::new(AtomicUsize::new(0));
            let c = Arc::clone(&calls);
            let flow = SamlBearerFlow::from_fn(
                move || {
                    let n = c.fetch_add(1, Ordering::SeqCst) + 1;
                    async move { Ok(SamlAssertion::xml(format!("<assertion n='{n}'/>"))) }
                },
                format!("{}/services/oauth2/token", server.uri()),
            );
            assert_eq!(flow.authenticate().await.must().as_str(), "t1");
            assert_eq!(flow.refresh().await.must().as_str(), "t2");
            assert_eq!(calls.load(Ordering::SeqCst), 2);
        }

        #[tokio::test]
        async fn rejected_assertion_is_a_token_request_error() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                    "error": "invalid_grant",
                    "error_description": "invalid assertion"
                })))
                .mount(&server)
                .await;
            let flow = SamlBearerFlow::with_assertion(
                SamlAssertion::xml("<expired/>"),
                format!("{}/services/oauth2/token", server.uri()),
            );
            let err = flow.authenticate().await.err().must();
            let shown = err.to_string();
            assert!(
                matches!(
                    err,
                    ForceError::Authentication(AuthenticationError::TokenRequestFailed(_))
                ),
                "{err:?}"
            );
            assert!(shown.contains("SAML bearer assertion rejected"), "{shown}");
            assert!(shown.contains("invalid assertion"), "{shown}");
        }

        #[tokio::test]
        async fn provider_error_stops_before_any_request() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(500))
                .expect(0)
                .mount(&server)
                .await;
            let flow = SamlBearerFlow::from_fn(
                || async { Err("IdP unreachable".into()) },
                format!("{}/services/oauth2/token", server.uri()),
            );
            let err = flow.authenticate().await.err().must();
            assert!(err.to_string().contains("IdP unreachable"), "{err}");
        }

        #[tokio::test]
        async fn oversized_assertion_is_rejected_before_any_request() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(500))
                .expect(0)
                .mount(&server)
                .await;
            let flow = SamlBearerFlow::with_assertion(
                SamlAssertion::xml("x".repeat(MAX_ASSERTION_BYTES)),
                format!("{}/services/oauth2/token", server.uri()),
            );
            let err = flow.authenticate().await.err().must();
            assert!(err.to_string().contains("larger than 1 MiB"), "{err}");
        }

        #[tokio::test]
        async fn works_end_to_end_with_client_builder() {
            use crate::api::RestOperation;
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/services/oauth2/token"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(token_json(&server.uri(), "t1")),
                )
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/services/data/v68.0/query"))
                .and(wiremock::matchers::header("authorization", "Bearer t1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "totalSize": 0, "done": true, "records": []
                })))
                .expect(1)
                .mount(&server)
                .await;
            let flow = SamlBearerFlow::with_assertion(
                SamlAssertion::xml("<a/>"),
                format!("{}/services/oauth2/token", server.uri()),
            );
            let client = crate::client::builder()
                .authenticate(flow)
                .build()
                .await
                .must();
            let r = client
                .rest()
                .query::<serde_json::Value>("SELECT Id FROM Account")
                .await
                .must();
            assert_eq!(r.total_size, 0);
        }
    }
}
