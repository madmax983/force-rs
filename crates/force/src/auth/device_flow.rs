//! OAuth 2.0 Device Flow, for headless CLIs and devices without a browser.
//!
//! 1. [`DeviceFlow::start`] posts `response_type=device_code` to
//!    `/services/oauth2/token` and returns a [`DeviceAuthorization`]: a user
//!    code and a verification URL.
//! 2. The user opens the URL on any device, signs in and enters the code.
//! 3. [`DeviceFlow::wait_for_token`] polls with `grant_type=device` at the
//!    server's `interval`, backs off on `slow_down`, and stops on denial or
//!    expiry (Salesforce codes live 10 minutes).
//!
//! As an [`Authenticator`], `DeviceFlow` does all three steps on its own and
//! shows the code through its prompt (stderr by default, see
//! [`DeviceFlow::on_prompt`]). A `refresh_token` (app scope
//! `refresh_token`) is stored and used first on every later token request,
//! so the user is asked again only once it is revoked or expired.
//!
//! Requires the `device_flow` feature.
//!
//! # Example
//!
//! ```no_run
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use force::auth::DeviceFlow;
//! use force::client::ForceClientBuilder;
//!
//! let auth = DeviceFlow::new_production("consumer-key")
//!     .scope("api refresh_token")
//!     .on_prompt(|a| {
//!         println!("Open {} and enter {}", a.verification_uri(), a.user_code());
//!     });
//! // `build` runs the flow: prompts, then polls until the user approves.
//! let client = ForceClientBuilder::new().authenticate(auth).build().await?;
//! # Ok(())
//! # }
//! ```

use crate::auth::authenticator::Authenticator;
use crate::auth::token::{AccessToken, TokenResponse};
use crate::error::{AuthenticationError, ForceError, HttpError, Result};
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, RwLock};
use tokio::time::Instant;

/// Salesforce's grant type for the polling request.
const DEVICE_GRANT: &str = "device";

/// Wait between polls when the server sends no `interval` (RFC 8628 §3.2).
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);

/// Code lifetime when the server sends no `expires_in`. Salesforce: 10 minutes.
const DEFAULT_EXPIRES_IN: Duration = Duration::from_mins(10);

/// Added to the interval on every `slow_down` (RFC 8628 §3.5).
const SLOW_DOWN_STEP: Duration = Duration::from_secs(5);

/// Upper bound on any server-sent interval, so a bad value cannot hang a caller.
const MAX_INTERVAL: Duration = Duration::from_mins(1);

/// The device-code response: what the user needs, plus the polling state.
///
/// The `device_code` is secret and redacted from `Debug`.
#[derive(Clone)]
pub struct DeviceAuthorization {
    device_code: SecretString,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    interval: Duration,
    expires_at: Instant,
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: SecretString,
    user_code: String,
    verification_uri: String,
    #[serde(default)]
    verification_uri_complete: Option<String>,
    #[serde(default)]
    interval: Option<u64>,
    #[serde(default)]
    expires_in: Option<u64>,
}

impl DeviceAuthorization {
    fn from_response(r: DeviceCodeResponse, now: Instant) -> Self {
        let interval = r
            .interval
            .map_or(DEFAULT_INTERVAL, Duration::from_secs)
            .min(MAX_INTERVAL);
        let expires_in = r.expires_in.map_or(DEFAULT_EXPIRES_IN, Duration::from_secs);
        Self {
            device_code: r.device_code,
            user_code: r.user_code,
            verification_uri: r.verification_uri,
            verification_uri_complete: r.verification_uri_complete,
            interval,
            expires_at: now + expires_in,
        }
    }

    /// The code the user types at [`verification_uri`](Self::verification_uri).
    #[must_use]
    pub fn user_code(&self) -> &str {
        &self.user_code
    }

    /// The page where the user enters the code.
    #[must_use]
    pub fn verification_uri(&self) -> &str {
        &self.verification_uri
    }

    /// A URL with the code filled in, when the server sends one (RFC 8628).
    /// Salesforce does not today.
    #[must_use]
    pub fn verification_uri_complete(&self) -> Option<&str> {
        self.verification_uri_complete.as_deref()
    }

    /// The current minimum wait between polls.
    #[must_use]
    pub const fn interval(&self) -> Duration {
        self.interval
    }

    /// When the codes stop working.
    #[must_use]
    pub const fn expires_at(&self) -> Instant {
        self.expires_at
    }

    /// True once the codes have expired.
    #[must_use]
    pub fn is_expired(&self) -> bool {
        Instant::now() >= self.expires_at
    }
}

impl fmt::Debug for DeviceAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthorization")
            .field("device_code", &"[REDACTED]")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("verification_uri_complete", &self.verification_uri_complete)
            .field("interval", &self.interval)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Result of one poll ([`DeviceFlow::poll`]).
#[derive(Debug)]
#[non_exhaustive]
pub enum DevicePoll {
    /// The user approved. Boxed: a token is much larger than the other states.
    Token(Box<AccessToken>),
    /// The user has not finished yet (`authorization_pending`). Poll again
    /// after [`DeviceAuthorization::interval`].
    Pending,
    /// Polling too fast (`slow_down`). The authorization's interval has been
    /// raised by 5 s; wait that long before the next poll.
    SlowDown,
}

type PromptFn = dyn Fn(&DeviceAuthorization) + Send + Sync;

/// OAuth 2.0 Device Flow authenticator.
///
/// Use with [`ForceClientBuilder::authenticate`](crate::client::ForceClientBuilder),
/// or drive the steps yourself with [`start`](Self::start),
/// [`poll`](Self::poll) and [`wait_for_token`](Self::wait_for_token).
///
/// # App requirements
///
/// Since 2026-11-30 Salesforce [rejects this flow][kb] from Connected Apps and
/// packaged apps. The app must be an External Client App with:
///
/// - the distribution state **Local**;
/// - **Enable Device Flow** on, and no other OAuth flow;
/// - a callback URL of `https://localhost`, a custom URL scheme, your My Domain,
///   a custom domain set up in the org, or a Salesforce domain.
///
/// [kb]: https://help.salesforce.com/s/articleView?id=005461280&type=1
#[derive(Clone)]
pub struct DeviceFlow {
    client_id: String,
    client_secret: Option<SecretString>,
    token_url: String,
    scope: Option<String>,
    http_client: reqwest::Client,
    prompt: Arc<PromptFn>,
    refresh_token: Arc<RwLock<Option<SecretString>>>,
    /// Token from a manual `wait_for_token`, handed to the next `authenticate`.
    ready: Arc<Mutex<Option<AccessToken>>>,
    slow_down_step: Duration,
    /// DPoP signer (feature `dpop`).
    dpop: crate::auth::DpopHandle,
}

impl fmt::Debug for DeviceFlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceFlow")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("token_url", &self.token_url)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

fn default_prompt(a: &DeviceAuthorization) {
    eprintln!(
        "To sign in to Salesforce, open {} and enter the code {}",
        a.verification_uri(),
        a.user_code()
    );
}

impl DeviceFlow {
    /// Creates a flow for the External Client App `client_id` (consumer key).
    pub fn new(client_id: impl Into<String>, token_url: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            client_secret: None,
            token_url: token_url.into(),
            scope: None,
            http_client: crate::auth::default_auth_http_client(),
            prompt: Arc::new(default_prompt),
            refresh_token: Arc::new(RwLock::new(None)),
            ready: Arc::new(Mutex::new(None)),
            slow_down_step: SLOW_DOWN_STEP,
            dpop: crate::auth::DpopHandle::default(),
        }
    }

    /// [`new`](Self::new) against `login.salesforce.com`.
    pub fn new_production(client_id: impl Into<String>) -> Self {
        Self::new(client_id, crate::auth::PRODUCTION_TOKEN_URL)
    }

    /// [`new`](Self::new) against `test.salesforce.com`.
    pub fn new_sandbox(client_id: impl Into<String>) -> Self {
        Self::new(client_id, crate::auth::SANDBOX_TOKEN_URL)
    }

    /// Sends a consumer secret on the token and refresh requests, for apps
    /// that require one. Most device-flow apps are public and need none.
    #[must_use]
    pub fn with_client_secret(mut self, secret: impl Into<String>) -> Self {
        self.client_secret = Some(SecretString::new(secret.into().into()));
        self
    }

    /// Space-separated scopes, e.g. `"api refresh_token"`. Omitted, Salesforce
    /// grants every scope on the Connected App.
    #[must_use]
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    /// Replaces how the user code is shown when the flow runs as an
    /// [`Authenticator`]. The default prints one line to stderr.
    #[must_use]
    pub fn on_prompt<F>(mut self, prompt: F) -> Self
    where
        F: Fn(&DeviceAuthorization) + Send + Sync + 'static,
    {
        self.prompt = Arc::new(prompt);
        self
    }

    /// Sets a custom HTTP client for token requests.
    #[must_use]
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.http_client = client;
        self
    }

    /// Signs token requests and API calls with DPoP (RFC 9449), for an app
    /// with **Require DPoP**. See [`Dpop`](crate::auth::Dpop).
    #[cfg(feature = "dpop")]
    #[must_use]
    pub fn with_dpop(mut self, dpop: crate::auth::Dpop) -> Self {
        self.dpop = Some(dpop);
        self
    }

    #[cfg(test)]
    const fn with_slow_down_step(mut self, step: Duration) -> Self {
        self.slow_down_step = step;
        self
    }

    /// The token endpoint URL.
    #[must_use]
    pub fn token_url(&self) -> &str {
        &self.token_url
    }

    /// The stored refresh token, for persisting a session across runs.
    ///
    /// # Security
    ///
    /// Exposes the secret refresh token; store it securely.
    pub async fn refresh_token(&self) -> Option<String> {
        self.refresh_token
            .read()
            .await
            .as_ref()
            .map(|s| s.expose_secret().to_string())
    }

    /// Seeds a persisted refresh token, so the next token request uses it
    /// instead of asking the user.
    pub async fn set_refresh_token(&self, refresh_token: impl Into<String>) {
        *self.refresh_token.write().await = Some(SecretString::new(refresh_token.into().into()));
    }

    /// Step 1: requests a device code and user code.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or the app is not enabled for
    /// the device flow (`invalid_client` / `invalid_grant`).
    pub async fn start(&self) -> Result<DeviceAuthorization> {
        let mut params: Vec<(&str, &str)> = vec![
            ("response_type", "device_code"),
            ("client_id", self.client_id.as_str()),
        ];
        if let Some(scope) = &self.scope {
            params.push(("scope", scope.as_str()));
        }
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
                Some("device code request rejected"),
            )
            .await);
        }
        let bytes = crate::http::error::read_capped_body_bytes(response, 1024 * 1024).await?;
        let raw: DeviceCodeResponse =
            serde_json::from_slice(&bytes).map_err(crate::error::SerializationError::from)?;
        Ok(DeviceAuthorization::from_response(raw, Instant::now()))
    }

    /// Step 3, once: asks whether the user has approved yet.
    ///
    /// On [`DevicePoll::SlowDown`] the authorization's interval is raised.
    /// On a token, its refresh token (if any) is stored.
    ///
    /// # Errors
    ///
    /// Returns [`AuthenticationError::TokenRequestFailed`] when the user
    /// denied access (`access_denied`) or the code expired (`expired_token`,
    /// or Salesforce's `invalid_grant`), and any transport error.
    pub async fn poll(&self, authorization: &mut DeviceAuthorization) -> Result<DevicePoll> {
        let mut params: Vec<(&str, &str)> = vec![
            ("grant_type", DEVICE_GRANT),
            ("client_id", self.client_id.as_str()),
            ("code", authorization.device_code.expose_secret()),
        ];
        if let Some(secret) = &self.client_secret {
            params.push(("client_secret", secret.expose_secret()));
        }
        match self.request(&params, None).await {
            Ok(token) => Ok(DevicePoll::Token(Box::new(self.accept(token).await))),
            Err(e) => match oauth_error_code(&e) {
                Some("authorization_pending") => Ok(DevicePoll::Pending),
                Some("slow_down") => {
                    authorization.interval =
                        (authorization.interval + self.slow_down_step).min(MAX_INTERVAL);
                    Ok(DevicePoll::SlowDown)
                }
                Some("access_denied") => Err(device_error(&e, "the user denied access")),
                Some("expired_token" | "invalid_grant") => Err(device_error(
                    &e,
                    "the device code expired or was already used; call start() again",
                )),
                _ => Err(e),
            },
        }
    }

    /// Step 3: polls at the authorization's interval until the user approves,
    /// denies or the code expires.
    ///
    /// The token is also kept for the next [`Authenticator::authenticate`],
    /// so a flow driven by hand can then go to
    /// [`ForceClientBuilder::authenticate`](crate::client::ForceClientBuilder)
    /// without asking the user twice.
    ///
    /// # Errors
    ///
    /// As [`poll`](Self::poll), plus an expiry error if the code lifetime
    /// runs out while the user is still pending.
    pub async fn wait_for_token(
        &self,
        authorization: &mut DeviceAuthorization,
    ) -> Result<AccessToken> {
        let token = self.poll_until_done(authorization).await?;
        *self.ready.lock().await = Some(token.clone());
        Ok(token)
    }

    async fn poll_until_done(
        &self,
        authorization: &mut DeviceAuthorization,
    ) -> Result<AccessToken> {
        loop {
            if authorization.is_expired() {
                return Err(expired());
            }
            tokio::time::sleep_until(
                (Instant::now() + authorization.interval).min(authorization.expires_at),
            )
            .await;
            if authorization.is_expired() {
                return Err(expired());
            }
            match self.poll(authorization).await? {
                DevicePoll::Token(token) => return Ok(*token),
                DevicePoll::Pending | DevicePoll::SlowDown => {}
            }
        }
    }

    /// Exchanges the stored refresh token. `None` when there is none or
    /// Salesforce rejects it (it is then cleared).
    async fn try_refresh(&self) -> Result<Option<AccessToken>> {
        let Some(rt) = self.refresh_token.read().await.clone() else {
            return Ok(None);
        };
        let mut params: Vec<(&str, &str)> = vec![
            ("grant_type", "refresh_token"),
            ("client_id", self.client_id.as_str()),
            ("refresh_token", rt.expose_secret()),
        ];
        if let Some(secret) = &self.client_secret {
            params.push(("client_secret", secret.expose_secret()));
        }
        match self.request(&params, None).await {
            Ok(token) => Ok(Some(self.accept(token).await)),
            Err(e)
                if matches!(e, ForceError::Authentication(_)) || oauth_error_code(&e).is_some() =>
            {
                tracing::warn!(error = %e, "device flow refresh token rejected; asking the user again");
                let mut stored = self.refresh_token.write().await;
                if stored.as_ref().map(ExposeSecret::expose_secret) == Some(rt.expose_secret()) {
                    *stored = None;
                }
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    async fn request(&self, params: &[(&str, &str)], ctx: Option<&str>) -> Result<TokenResponse> {
        crate::auth::request_token(&self.http_client, &self.token_url, params, &self.dpop, ctx)
            .await
    }

    async fn accept(&self, token: TokenResponse) -> AccessToken {
        if let Some(rt) = &token.refresh_token {
            *self.refresh_token.write().await = Some(rt.clone());
        }
        AccessToken::from_response(token).with_dpop_handle(&self.dpop)
    }
}

/// The OAuth `error` code inside a token-endpoint error from
/// [`crate::auth::request_token`] called with no context: either
/// `TokenRequestFailed("{error}: {description}")` or, when the body had no
/// `error_description`, an HTTP 400 whose message is the JSON body.
fn oauth_error_code(e: &ForceError) -> Option<&str> {
    #[derive(Deserialize)]
    struct Code<'a> {
        error: &'a str,
    }
    match e {
        ForceError::Authentication(AuthenticationError::TokenRequestFailed(msg)) => {
            msg.split_once(": ").map(|(code, _)| code)
        }
        ForceError::Http(HttpError::StatusError {
            status_code: 400 | 401,
            message,
        }) => serde_json::from_str::<Code<'_>>(message)
            .ok()
            .map(|c| c.error),
        _ => None,
    }
}

fn device_error(source: &ForceError, what: &str) -> ForceError {
    let detail = match source {
        ForceError::Authentication(AuthenticationError::TokenRequestFailed(m)) => m.clone(),
        ForceError::Http(HttpError::StatusError { message, .. }) => message.clone(),
        other => other.to_string(),
    };
    ForceError::Authentication(AuthenticationError::TokenRequestFailed(format!(
        "device flow: {what} ({detail})"
    )))
}

fn expired() -> ForceError {
    ForceError::Authentication(AuthenticationError::TokenRequestFailed(
        "device flow: the device code expired before the user approved; call start() again"
            .to_string(),
    ))
}

#[async_trait]
impl Authenticator for DeviceFlow {
    /// Uses, in order: a token from a finished [`DeviceFlow::wait_for_token`],
    /// the stored refresh token, then the full flow with a prompt.
    async fn authenticate(&self) -> Result<AccessToken> {
        let ready = self.ready.lock().await.take();
        if let Some(token) = ready {
            return Ok(token);
        }
        if let Some(token) = self.try_refresh().await? {
            return Ok(token);
        }
        let mut authorization = self.start().await?;
        (self.prompt)(&authorization);
        self.poll_until_done(&mut authorization).await
    }

    async fn refresh(&self) -> Result<AccessToken> {
        self.authenticate().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::must::Must;

    fn raw(interval: Option<u64>, expires_in: Option<u64>) -> DeviceCodeResponse {
        DeviceCodeResponse {
            device_code: SecretString::new("dc-secret".into()),
            user_code: "ABCD1234".into(),
            verification_uri: "https://login.salesforce.com/setup/connect".into(),
            verification_uri_complete: None,
            interval,
            expires_in,
        }
    }

    #[test]
    fn defaults_interval_and_lifetime() {
        let now = Instant::now();
        let a = DeviceAuthorization::from_response(raw(None, None), now);
        assert_eq!(a.interval(), DEFAULT_INTERVAL);
        assert_eq!(a.expires_at(), now + DEFAULT_EXPIRES_IN);
        assert!(!a.is_expired());
    }

    #[test]
    fn caps_server_interval() {
        let a = DeviceAuthorization::from_response(raw(Some(3600), Some(30)), Instant::now());
        assert_eq!(a.interval(), MAX_INTERVAL);
    }

    #[test]
    fn debug_redacts_device_code_and_secret() {
        let a = DeviceAuthorization::from_response(raw(Some(5), None), Instant::now());
        let shown = format!("{a:?}");
        assert!(!shown.contains("dc-secret"), "{shown}");
        assert!(shown.contains("ABCD1234"), "{shown}");
        let flow = DeviceFlow::new_production("cid").with_client_secret("shh");
        let shown = format!("{flow:?}");
        assert!(!shown.contains("shh"), "{shown}");
        assert!(shown.contains("login.salesforce.com"), "{shown}");
        assert!(
            DeviceFlow::new_sandbox("cid")
                .token_url()
                .contains("test.salesforce.com")
        );
    }

    #[test]
    fn reads_error_codes_from_both_error_shapes() {
        let a = ForceError::Authentication(AuthenticationError::TokenRequestFailed(
            "authorization_pending: authorization pending".into(),
        ));
        assert_eq!(oauth_error_code(&a), Some("authorization_pending"));
        let b = ForceError::Http(HttpError::StatusError {
            status_code: 400,
            message: r#"{"error":"slow_down"}"#.into(),
        });
        assert_eq!(oauth_error_code(&b), Some("slow_down"));
        let c = ForceError::Http(HttpError::StatusError {
            status_code: 500,
            message: r#"{"error":"slow_down"}"#.into(),
        });
        assert_eq!(oauth_error_code(&c), None);
    }

    proptest::proptest! {
        /// Neither a server interval nor repeated slow_downs push the wait past MAX_INTERVAL.
        #[test]
        fn prop_interval_bounded(secs in proptest::prelude::any::<u32>(), bumps in 0usize..30) {
            let mut a = DeviceAuthorization::from_response(raw(Some(u64::from(secs)), None), Instant::now());
            for _ in 0..bumps {
                a.interval = (a.interval + SLOW_DOWN_STEP).min(MAX_INTERVAL);
            }
            proptest::prop_assert!(a.interval() <= MAX_INTERVAL);
        }
    }

    #[cfg(feature = "mock")]
    mod integration {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wiremock::matchers::{body_string_contains, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        fn token_url(server: &MockServer) -> String {
            format!("{}/services/oauth2/token", server.uri())
        }

        fn token_json(uri: &str, token: &str, refresh: Option<&str>) -> serde_json::Value {
            let mut v = serde_json::json!({
                "access_token": token,
                "instance_url": uri,
                "token_type": "Bearer",
                "issued_at": "1700000000000",
                "signature": "sig"
            });
            if let Some(rt) = refresh {
                v["refresh_token"] = rt.into();
            }
            v
        }

        fn error(code: &str) -> ResponseTemplate {
            ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": code,
                "error_description": code.replace('_', " ")
            }))
        }

        async fn mount_device_code(server: &MockServer, interval: u64, expires_in: Option<u64>) {
            let mut body = serde_json::json!({
                "device_code": "DEVICE",
                "user_code": "USER1234",
                "verification_uri": "https://login.salesforce.com/setup/connect",
                "interval": interval
            });
            if let Some(e) = expires_in {
                body["expires_in"] = e.into();
            }
            Mock::given(method("POST"))
                .and(path("/services/oauth2/token"))
                .and(body_string_contains("response_type=device_code"))
                .and(body_string_contains("client_id=cid"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .expect(1)
                .mount(server)
                .await;
        }

        /// Answers successive polls with `steps`, then repeats the last one.
        async fn mount_polls(
            server: &MockServer,
            steps: Vec<ResponseTemplate>,
        ) -> Arc<AtomicUsize> {
            let calls = Arc::new(AtomicUsize::new(0));
            let c = Arc::clone(&calls);
            Mock::given(method("POST"))
                .and(body_string_contains("grant_type=device"))
                .and(body_string_contains("code=DEVICE"))
                .respond_with(move |_: &wiremock::Request| {
                    let n = c.fetch_add(1, Ordering::SeqCst);
                    steps[n.min(steps.len() - 1)].clone()
                })
                .mount(server)
                .await;
            calls
        }

        #[tokio::test]
        async fn start_returns_codes_and_sends_scope() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(body_string_contains("scope=api+refresh_token"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "device_code": "DEVICE", "user_code": "USER1234",
                    "verification_uri": "https://x/setup/connect", "interval": 7
                })))
                .expect(1)
                .mount(&server)
                .await;
            let flow = DeviceFlow::new("cid", token_url(&server)).scope("api refresh_token");
            let a = flow.start().await.must();
            assert_eq!(a.user_code(), "USER1234");
            assert_eq!(a.verification_uri(), "https://x/setup/connect");
            assert_eq!(a.interval(), Duration::from_secs(7));
            assert_eq!(a.verification_uri_complete(), None);
        }

        #[tokio::test]
        async fn start_rejection_is_a_token_request_error() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(error("invalid_client_id"))
                .mount(&server)
                .await;
            let err = DeviceFlow::new("cid", token_url(&server))
                .start()
                .await
                .err()
                .must();
            assert!(
                err.to_string().contains("device code request rejected"),
                "{err}"
            );
        }

        #[tokio::test]
        async fn authenticate_prompts_then_polls_through_pending_and_slow_down() {
            let server = MockServer::start().await;
            mount_device_code(&server, 0, None).await;
            let calls = mount_polls(
                &server,
                vec![
                    error("authorization_pending"),
                    error("slow_down"),
                    ResponseTemplate::new(200).set_body_json(token_json(
                        &server.uri(),
                        "t1",
                        Some("rt1"),
                    )),
                ],
            )
            .await;
            let shown = Arc::new(std::sync::Mutex::new(String::new()));
            let s = Arc::clone(&shown);
            let flow = DeviceFlow::new("cid", token_url(&server))
                .with_slow_down_step(Duration::from_millis(1))
                .on_prompt(move |a| {
                    if let Ok(mut g) = s.lock() {
                        *g = format!("{} {}", a.verification_uri(), a.user_code());
                    }
                });
            let token = flow.authenticate().await.must();
            assert_eq!(token.as_str(), "t1");
            assert_eq!(calls.load(Ordering::SeqCst), 3);
            assert_eq!(
                shown.lock().map(|g| g.clone()).must(),
                "https://login.salesforce.com/setup/connect USER1234"
            );
            assert_eq!(flow.refresh_token().await.as_deref(), Some("rt1"));
        }

        #[tokio::test]
        async fn poll_reports_each_state() {
            let server = MockServer::start().await;
            mount_device_code(&server, 5, None).await;
            mount_polls(
                &server,
                vec![
                    error("authorization_pending"),
                    error("slow_down"),
                    ResponseTemplate::new(200).set_body_json(token_json(&server.uri(), "t1", None)),
                ],
            )
            .await;
            let flow = DeviceFlow::new("cid", token_url(&server));
            let mut a = flow.start().await.must();
            assert!(matches!(
                flow.poll(&mut a).await.must(),
                DevicePoll::Pending
            ));
            assert!(matches!(
                flow.poll(&mut a).await.must(),
                DevicePoll::SlowDown
            ));
            assert_eq!(a.interval(), Duration::from_secs(10));
            assert!(matches!(
                flow.poll(&mut a).await.must(),
                DevicePoll::Token(_)
            ));
            assert_eq!(flow.refresh_token().await, None);
        }

        #[tokio::test]
        async fn denial_stops_polling() {
            let server = MockServer::start().await;
            mount_device_code(&server, 0, None).await;
            let calls = mount_polls(&server, vec![error("access_denied")]).await;
            let err = DeviceFlow::new("cid", token_url(&server))
                .on_prompt(|_| {})
                .authenticate()
                .await
                .err()
                .must();
            assert!(err.to_string().contains("denied access"), "{err}");
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }

        #[tokio::test]
        async fn server_expiry_stops_polling() {
            let server = MockServer::start().await;
            mount_device_code(&server, 0, None).await;
            mount_polls(&server, vec![error("invalid_grant")]).await;
            let err = DeviceFlow::new("cid", token_url(&server))
                .on_prompt(|_| {})
                .authenticate()
                .await
                .err()
                .must();
            assert!(
                matches!(
                    err,
                    ForceError::Authentication(AuthenticationError::TokenRequestFailed(_))
                ),
                "{err:?}"
            );
            assert!(err.to_string().contains("expired"), "{err}");
        }

        #[tokio::test]
        async fn local_deadline_stops_a_pending_flow() {
            let server = MockServer::start().await;
            mount_device_code(&server, 0, Some(0)).await;
            let calls = mount_polls(&server, vec![error("authorization_pending")]).await;
            let err = DeviceFlow::new("cid", token_url(&server))
                .on_prompt(|_| {})
                .authenticate()
                .await
                .err()
                .must();
            assert!(
                err.to_string().contains("expired before the user approved"),
                "{err}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn other_errors_pass_through() {
            let server = MockServer::start().await;
            mount_device_code(&server, 0, None).await;
            mount_polls(
                &server,
                vec![ResponseTemplate::new(500).set_body_string("boom")],
            )
            .await;
            let err = DeviceFlow::new("cid", token_url(&server))
                .on_prompt(|_| {})
                .authenticate()
                .await
                .err()
                .must();
            assert!(matches!(err, ForceError::Http(_)), "{err:?}");
        }

        #[tokio::test]
        async fn stored_refresh_token_skips_the_prompt_and_rotates() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(body_string_contains("grant_type=refresh_token"))
                .and(body_string_contains("refresh_token=old"))
                .and(body_string_contains("client_secret=sec"))
                .respond_with(ResponseTemplate::new(200).set_body_json(token_json(
                    &server.uri(),
                    "t2",
                    Some("new"),
                )))
                .expect(1)
                .mount(&server)
                .await;
            let flow = DeviceFlow::new("cid", token_url(&server))
                .with_client_secret("sec")
                .on_prompt(|_| panic!("must not prompt"));
            flow.set_refresh_token("old").await;
            assert_eq!(flow.refresh().await.must().as_str(), "t2");
            assert_eq!(flow.refresh_token().await.as_deref(), Some("new"));
        }

        #[tokio::test]
        async fn rejected_refresh_token_falls_back_to_the_prompt() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(body_string_contains("grant_type=refresh_token"))
                .respond_with(error("invalid_grant"))
                .expect(1)
                .mount(&server)
                .await;
            mount_device_code(&server, 0, None).await;
            mount_polls(
                &server,
                vec![ResponseTemplate::new(200).set_body_json(token_json(
                    &server.uri(),
                    "t3",
                    None,
                ))],
            )
            .await;
            let prompts = Arc::new(AtomicUsize::new(0));
            let p = Arc::clone(&prompts);
            let flow = DeviceFlow::new("cid", token_url(&server)).on_prompt(move |_| {
                p.fetch_add(1, Ordering::SeqCst);
            });
            flow.set_refresh_token("revoked").await;
            assert_eq!(flow.authenticate().await.must().as_str(), "t3");
            assert_eq!(prompts.load(Ordering::SeqCst), 1);
            assert_eq!(flow.refresh_token().await, None);
        }

        #[tokio::test]
        async fn refresh_rejection_without_description_still_prompts() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(body_string_contains("grant_type=refresh_token"))
                .respond_with(
                    ResponseTemplate::new(400)
                        .set_body_json(serde_json::json!({ "error": "invalid_grant" })),
                )
                .expect(1)
                .mount(&server)
                .await;
            mount_device_code(&server, 0, None).await;
            mount_polls(
                &server,
                vec![ResponseTemplate::new(200).set_body_json(token_json(
                    &server.uri(),
                    "t4",
                    None,
                ))],
            )
            .await;
            let flow = DeviceFlow::new("cid", token_url(&server)).on_prompt(|_| {});
            flow.set_refresh_token("revoked").await;
            assert_eq!(flow.authenticate().await.must().as_str(), "t4");
            assert_eq!(flow.refresh_token().await, None);
        }

        #[tokio::test]
        async fn refresh_server_error_is_returned_and_keeps_the_token() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(body_string_contains("grant_type=refresh_token"))
                .respond_with(ResponseTemplate::new(503).set_body_string("down"))
                .mount(&server)
                .await;
            let flow = DeviceFlow::new("cid", token_url(&server))
                .on_prompt(|_| panic!("must not prompt on a transport error"));
            flow.set_refresh_token("keep").await;
            assert!(flow.authenticate().await.is_err());
            assert_eq!(flow.refresh_token().await.as_deref(), Some("keep"));
        }

        #[tokio::test]
        async fn manual_wait_hands_the_token_to_the_client_builder() {
            use crate::api::RestOperation;
            let server = MockServer::start().await;
            mount_device_code(&server, 0, None).await;
            let polls = mount_polls(
                &server,
                vec![ResponseTemplate::new(200).set_body_json(token_json(
                    &server.uri(),
                    "t1",
                    None,
                ))],
            )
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
            let flow = DeviceFlow::new("cid", token_url(&server))
                .on_prompt(|_| panic!("manual flow must not prompt again"));
            let mut a = flow.start().await.must();
            flow.wait_for_token(&mut a).await.must();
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
            assert_eq!(polls.load(Ordering::SeqCst), 1);
        }
    }
}
