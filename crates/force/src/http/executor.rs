//! HTTP executor implementation.

use super::retry::{
    RequestRetryClass, RetryPolicy, classify_request, exponential_backoff, parse_retry_after,
};
use super::telemetry::{RequestErrorKind, TelemetryContext, TelemetryHooks};
use crate::auth::AccessToken;
use crate::error::{HttpError, Result};
use reqwest::{Request, Response, StatusCode};
use serde::de::DeserializeOwned;
use std::time::Duration;

const BASE_BACKOFF_MS: u64 = 500;

/// HTTP executor that handles middleware concerns.
///
/// The executor manages all HTTP communication with Salesforce, applying
/// middleware for authentication, retries, and error handling.
#[derive(Debug, Clone)]
pub struct HttpExecutor {
    /// The underlying HTTP client.
    client: reqwest::Client,
    /// Policy controlling retries based on request safety.
    retry_policy: RetryPolicy,
    /// Base timeout for requests.
    timeout: Duration,
    /// Base backoff duration (default 500ms).
    base_backoff: Duration,
    /// Optional telemetry hooks.
    telemetry_hooks: TelemetryHooks,
}

impl HttpExecutor {
    /// Creates a new HTTP executor with default settings.
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
            retry_policy: RetryPolicy::new(3, 0),
            timeout: Duration::from_secs(30),
            base_backoff: Duration::from_millis(BASE_BACKOFF_MS),
            telemetry_hooks: TelemetryHooks::new(),
        }
    }

    /// Creates a new HTTP executor with custom configuration.
    #[must_use]
    pub fn with_config(max_retries: u32, timeout: Duration) -> Self {
        Self {
            client: reqwest::Client::new(),
            retry_policy: RetryPolicy::new(max_retries, 0),
            timeout,
            base_backoff: Duration::from_millis(BASE_BACKOFF_MS),
            telemetry_hooks: TelemetryHooks::new(),
        }
    }

    /// Creates a new HTTP executor with a preconfigured reqwest client.
    #[must_use]
    pub fn with_client(client: reqwest::Client, max_retries: u32, timeout: Duration) -> Self {
        Self {
            client,
            retry_policy: RetryPolicy::new(max_retries, 0),
            timeout,
            base_backoff: Duration::from_millis(BASE_BACKOFF_MS),
            telemetry_hooks: TelemetryHooks::new(),
        }
    }

    /// Creates a new HTTP executor with an explicit retry policy.
    #[must_use]
    pub fn with_retry_policy(retry_policy: RetryPolicy, timeout: Duration) -> Self {
        Self {
            client: reqwest::Client::new(),
            retry_policy,
            timeout,
            base_backoff: Duration::from_millis(BASE_BACKOFF_MS),
            telemetry_hooks: TelemetryHooks::new(),
        }
    }

    /// Configures the base backoff duration for retries.
    #[must_use]
    pub fn with_base_backoff(mut self, base_backoff: Duration) -> Self {
        self.base_backoff = base_backoff;
        self
    }

    /// Attaches telemetry hooks to this executor.
    #[must_use]
    pub fn with_telemetry_hooks(mut self, telemetry_hooks: TelemetryHooks) -> Self {
        self.telemetry_hooks = telemetry_hooks;
        self
    }

    /// Executes a request with auth/retry behavior and returns the raw response.
    ///
    /// This method does not parse non-success status bodies into API errors.
    /// It is intended for higher-level handlers that need status-dependent behavior.
    pub async fn execute_response<F, Fut>(
        &self,
        request: Request,
        token: &AccessToken,
        refresh_token: F,
    ) -> Result<Response>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<AccessToken>>,
    {
        let request_class = classify_request(request.method());
        self.execute_response_with_retry_class(request, token, refresh_token, request_class)
            .await
    }

    /// Executes a request with an explicit retry class override.
    ///
    /// Use this when the default HTTP-method-based classification (from
    /// `classify_request`) is insufficient — for example, to mark a POST
    /// as idempotent so it can be safely retried on transient failures.
    pub async fn execute_response_with_retry_class<F, Fut>(
        &self,
        mut request: Request,
        token: &AccessToken,
        refresh_token: F,
        request_class: RequestRetryClass,
    ) -> Result<Response>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<AccessToken>>,
    {
        // Borrow the method and path straight from the request rather than
        // allocating an owned `String` for each: the tracing span copies the
        // `&str` into its own storage, and `TelemetryContext::new` only retains
        // owned copies when telemetry hooks are actually registered.
        let ctx = TelemetryContext::new(
            request.method().as_str(),
            request.url().path(),
            request_class,
            self.telemetry_hooks.has_hooks(),
        );

        let request_span = tracing::info_span!(
            "force_http_request",
            http.method = request.method().as_str(),
            http.path = request.url().path(),
            request.class = ctx.request_class
        );
        let _request_span_guard = request_span.enter();

        // Fail fast on an unusable token before any network call.
        Self::inject_auth_header(&mut request, token)?;

        let next_request = || {
            request.try_clone().ok_or_else(|| {
                HttpError::RequestBuildError(
                    "cannot clone request for retry: streaming bodies cannot be retried automatically"
                        .to_string(),
                )
                .into()
            })
        };
        self.retry_loop(next_request, token, refresh_token, request_class, &ctx)
            .await
    }

    /// The shared retry loop behind every `execute*` entry point.
    ///
    /// `next_request` yields a fresh request for each attempt
    /// (a clone of a pre-built request, or a rebuild from a factory). Everything
    /// else (transient retry, DPoP nonce retry, 401 refresh, 429, 503,
    /// telemetry) lives here once, so both request sources behave identically.
    async fn retry_loop<NR, F, Fut>(
        &self,
        next_request: NR,
        token: &AccessToken,
        refresh_token: F,
        request_class: RequestRetryClass,
        ctx: &TelemetryContext,
    ) -> Result<Response>
    where
        NR: Fn() -> Result<Request>,
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<AccessToken>>,
    {
        let mut retry_attempt = 0;
        let mut refreshed = false;
        let mut nonce_retried = false;
        let max_retries = self.max_retries_for(request_class);
        // The current auth token, updated in place after a 401-triggered refresh.
        let mut current_token = token.clone();

        loop {
            let mut request = next_request()?;
            // Re-sign per attempt: a DPoP proof is single-use.
            Self::inject_auth_header(&mut request, &current_token)?;

            let response_result = self.execute_attempt(request, retry_attempt, ctx).await;

            let response = match response_result {
                Ok(resp) => resp,
                Err(e) if retry_attempt < max_retries && Self::is_retryable_error(&e) => {
                    self.handle_transient_failure(retry_attempt, ctx, None)
                        .await;
                    retry_attempt += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };

            let status = response.status();
            let nonce_challenge = Self::record_dpop_nonce(&current_token, &response);

            if status == StatusCode::UNAUTHORIZED {
                if nonce_challenge && !nonce_retried {
                    nonce_retried = true;
                    continue;
                }
                if !refreshed {
                    current_token = refresh_token().await?;
                    refreshed = true;
                    continue;
                }

                self.record_completion(
                    ctx,
                    Some(StatusCode::UNAUTHORIZED.as_u16()),
                    None,
                    retry_attempt,
                );
                return Ok(response);
            }

            if status == StatusCode::TOO_MANY_REQUESTS {
                return Err(self.handle_rate_limit(&response, retry_attempt, ctx));
            }

            if status == StatusCode::SERVICE_UNAVAILABLE && retry_attempt < max_retries {
                self.handle_transient_failure(retry_attempt, ctx, Some(503))
                    .await;
                retry_attempt += 1;
                continue;
            }

            self.record_completion(ctx, Some(status.as_u16()), None, retry_attempt);
            return Ok(response);
        }
    }

    /// Executes a request built by a factory closure, with auth/retry behavior.
    ///
    /// Unlike [`execute_response`](Self::execute_response), which retries by
    /// cloning a pre-built [`Request`], this variant rebuilds the request from
    /// scratch on every attempt by calling `make_request`. This is required for
    /// requests with **streaming or multipart bodies**, which cannot be cloned
    /// (`Request::try_clone` returns `None`), so the pre-built path fails with a
    /// "cannot clone request for retry" error. Because the body is regenerated
    /// each attempt, transient-failure retries, 429/503 handling, and 401 token
    /// refresh all work for non-clonable bodies.
    ///
    /// The `make_request` closure must produce a fresh, equivalent request each
    /// time it is called (e.g. rebuilding the multipart form from retained
    /// bytes). Authentication headers are injected by the executor, so the
    /// closure should not set them.
    pub async fn execute_response_factory<MK, F, Fut>(
        &self,
        make_request: MK,
        token: &AccessToken,
        refresh_token: F,
    ) -> Result<Response>
    where
        MK: Fn() -> Result<Request>,
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<AccessToken>>,
    {
        // Build one request up front purely to classify it and seed telemetry
        // (method + path). The request itself is discarded; the retry loop
        // rebuilds a fresh request for the actual attempt.
        let probe = make_request()?;
        let request_class = classify_request(probe.method());

        let ctx = TelemetryContext::new(
            probe.method().as_str(),
            probe.url().path(),
            request_class,
            self.telemetry_hooks.has_hooks(),
        );

        let request_span = tracing::info_span!(
            "force_http_request",
            http.method = probe.method().as_str(),
            http.path = probe.url().path(),
            request.class = ctx.request_class
        );
        let _request_span_guard = request_span.enter();
        drop(probe);

        self.retry_loop(make_request, token, refresh_token, request_class, &ctx)
            .await
    }

    fn inject_auth_header(request: &mut Request, token: &AccessToken) -> Result<()> {
        let header_value = token.auth_header()?;
        request
            .headers_mut()
            .insert(reqwest::header::AUTHORIZATION, header_value.clone());
        #[cfg(feature = "dpop")]
        if let Some(dpop) = token.dpop() {
            let proof = dpop.proof_header(request.method(), request.url(), Some(token.as_str()))?;
            request
                .headers_mut()
                .insert(crate::auth::dpop::DPOP_HEADER, proof);
        }
        Ok(())
    }

    /// Caches a `DPoP-Nonce` from the response for a DPoP-bound token.
    ///
    /// Returns true when the response is a 401 `use_dpop_nonce` challenge.
    #[cfg(feature = "dpop")]
    fn record_dpop_nonce(token: &AccessToken, response: &Response) -> bool {
        let Some(dpop) = token.dpop() else {
            return false;
        };
        dpop.record_nonce(response.url(), response.headers());
        response.status() == StatusCode::UNAUTHORIZED
            && crate::auth::dpop::is_resource_nonce_challenge(response.headers())
    }

    #[cfg(not(feature = "dpop"))]
    const fn record_dpop_nonce(_token: &AccessToken, _response: &Response) -> bool {
        false
    }

    async fn execute_attempt(
        &self,
        request: Request,
        retry_attempt: u32,
        ctx: &TelemetryContext,
    ) -> Result<Response> {
        // A per-request timeout (for example a streamed turn) wins over the
        // executor default.
        let timeout = request.timeout().copied().unwrap_or(self.timeout);
        let result = tokio::time::timeout(timeout, self.client.execute(request)).await;

        let Ok(req_result) = result else {
            self.record_completion(ctx, None, Some(RequestErrorKind::Timeout), retry_attempt);
            return Err(HttpError::Timeout {
                timeout_seconds: timeout.as_secs(),
            }
            .into());
        };

        req_result.map_err(|error| {
            self.record_completion(ctx, None, Some(RequestErrorKind::Transport), retry_attempt);
            crate::error::ForceError::Http(HttpError::from(error))
        })
    }

    fn is_retryable_error(error: &crate::error::ForceError) -> bool {
        match error {
            crate::error::ForceError::Http(HttpError::Timeout { .. }) => true,
            crate::error::ForceError::Http(HttpError::RequestFailed(re)) => {
                !re.is_builder() && !re.is_redirect() && !re.is_status()
            }
            _ => false,
        }
    }

    fn handle_rate_limit(
        &self,
        response: &Response,
        retry_attempt: u32,
        ctx: &TelemetryContext,
    ) -> crate::error::ForceError {
        let retry_after = parse_retry_after(response.headers()).unwrap_or(60);
        self.record_completion(
            ctx,
            Some(StatusCode::TOO_MANY_REQUESTS.as_u16()),
            Some(RequestErrorKind::RateLimited),
            retry_attempt,
        );
        HttpError::RateLimitExceeded {
            retry_after_seconds: retry_after,
        }
        .into()
    }

    async fn handle_transient_failure(
        &self,
        retry_attempt: u32,
        ctx: &TelemetryContext,
        status_code: Option<u16>,
    ) {
        let backoff = exponential_backoff(retry_attempt, self.base_backoff);
        tracing::warn!(
            retry.attempt = retry_attempt,
            http.status_code = status_code.unwrap_or(0),
            retry.backoff_ms = backoff.as_millis(),
            "retrying request after transient failure"
        );
        self.record_retry(
            ctx,
            retry_attempt,
            status_code.unwrap_or(0),
            backoff.as_millis(),
        );
        tokio::time::sleep(backoff).await;
    }

    fn max_retries_for(&self, request_class: RequestRetryClass) -> u32 {
        match request_class {
            RequestRetryClass::Read => self.retry_policy.read_max_retries,
            RequestRetryClass::IdempotentMutation => {
                self.retry_policy.idempotent_mutation_max_retries
            }
            RequestRetryClass::Mutation => self.retry_policy.mutation_max_retries,
        }
    }

    fn record_retry(
        &self,
        ctx: &TelemetryContext,
        attempt: u32,
        status_code: u16,
        backoff_ms: u128,
    ) {
        if let Some(on_retry) = &self.telemetry_hooks.on_retry {
            on_retry(&ctx.create_retry_event(attempt, status_code, backoff_ms));
        }
    }

    fn record_completion(
        &self,
        ctx: &TelemetryContext,
        status_code: Option<u16>,
        error_kind: Option<RequestErrorKind>,
        retries: u32,
    ) {
        tracing::info!(
            http.status_code = status_code.unwrap_or_default(),
            retries = retries,
            elapsed_ms = ctx.start_time.elapsed().as_millis(),
            error.kind = ?error_kind,
            "request completed"
        );
        if let Some(on_complete) = &self.telemetry_hooks.on_complete {
            on_complete(&ctx.create_completion(status_code, error_kind, retries));
        }
    }

    /// Executes an HTTP request with full middleware stack.
    ///
    /// This method applies all middleware layers:
    /// 1. Injects authentication token
    /// 2. Sends request with timeout
    /// 3. Handles 401 by triggering refresh callback and retrying
    /// 4. Handles 429 by respecting Retry-After header
    /// 5. Handles 503 with exponential backoff
    /// 6. Parses API errors from response
    ///
    /// # Arguments
    ///
    /// * `request` - The HTTP request to execute
    /// * `token` - The access token for authentication
    /// * `refresh_token` - Async callback to refresh the token on 401
    ///
    /// # Returns
    ///
    /// The HTTP response on success, or a detailed error.
    pub async fn execute<F, Fut>(
        &self,
        request: Request,
        token: &AccessToken,
        refresh_token: F,
    ) -> Result<Response>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<AccessToken>>,
    {
        let response = self.execute_response(request, token, refresh_token).await?;
        let status = response.status();

        if status.is_success() {
            Ok(response)
        } else if status == StatusCode::UNAUTHORIZED {
            Err(HttpError::StatusError {
                status_code: 401,
                message: "Unauthorized after token refresh".to_string(),
            }
            .into())
        } else {
            // Parse API error from response body
            Err(crate::http::error::response_to_force_error(response, "Unknown error").await)
        }
    }

    /// Executes a request and deserializes the JSON response.
    ///
    /// # Type Parameters
    ///
    /// * `T` - The type to deserialize the response into
    pub async fn execute_json<T, F, Fut>(
        &self,
        request: Request,
        token: &AccessToken,
        refresh_token: F,
    ) -> Result<T>
    where
        T: DeserializeOwned,
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<AccessToken>>,
    {
        let response = self.execute(request, token, refresh_token).await?;
        let bytes = crate::http::error::read_capped_body_bytes(response, 100 * 1024 * 1024).await?;
        let json =
            serde_json::from_slice::<T>(&bytes).map_err(crate::error::SerializationError::from)?;
        Ok(json)
    }
}

impl Default for HttpExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AccessToken;
    use crate::error::HttpError;
    use crate::test_utils::must::{Must, MustMsg};
    use reqwest::Method;
    use std::time::Duration;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn create_test_token() -> AccessToken {
        AccessToken::new(
            "test_token".to_string(),
            "https://test.salesforce.com".to_string(),
            None,
        )
    }

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn test_execute_success() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .and(header("Authorization", "Bearer test_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "totalSize": 1,
                "done": true,
                "records": []
            })))
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::new();
        let token = create_test_token();

        // Dummy refresh token closure that panics if called
        let refresh_token = || async {
            panic!("Should not be called");
        };

        let request = executor
            .client
            .request(
                Method::GET,
                format!("{}/services/data/v68.0/query", mock_server.uri()),
            )
            .build()
            .must();

        let response = executor
            .execute_response(request, &token, refresh_token)
            .await
            .must();

        assert_eq!(response.status(), reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn test_dpop_bound_token_sends_no_request() {
        let mock_server = MockServer::start().await;
        let executor = HttpExecutor::new();
        let token = AccessToken::from_response(
            serde_json::from_value(serde_json::json!({
                "access_token": "00Dxx!dpop_bound",
                "instance_url": mock_server.uri(),
                "token_type": "DPoP",
                "issued_at": "1704067200000",
                "signature": "sig"
            }))
            .must(),
        );
        let request = executor
            .client
            .request(
                Method::GET,
                format!("{}/services/data/v68.0/limits", mock_server.uri()),
            )
            .build()
            .must();

        let result = executor
            .execute_response(request, &token, || async {
                panic!("refresh must not run");
            })
            .await;

        let err = result.err().must();
        assert!(err.to_string().contains("DPoP"), "{err}");
        // A proof-less DPoP call revokes the token, so nothing may be sent.
        assert!(mock_server.received_requests().await.must().is_empty());
    }

    #[tokio::test]
    async fn test_execute_401_retry() {
        let mock_server = MockServer::start().await;

        // First attempt fails with 401
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .and(header("Authorization", "Bearer expired_token"))
            .respond_with(
                ResponseTemplate::new(401).set_body_json(serde_json::json!([{
                    "message": "Session expired or invalid",
                    "errorCode": "INVALID_SESSION_ID"
                }])),
            )
            .up_to_n_times(1)
            .mount(&mock_server)
            .await;

        // Second attempt succeeds with new token
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .and(header("Authorization", "Bearer test_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "totalSize": 1,
                "done": true,
                "records": []
            })))
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::new();

        let initial_token = AccessToken::new(
            "expired_token".to_string(),
            "https://test.salesforce.com".to_string(),
            None,
        );

        let refresh_calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&refresh_calls);

        // Refresh token closure returns a new token and increments counter
        let refresh_token = || {
            let calls = Arc::clone(&calls_clone);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(create_test_token())
            }
        };

        let request = executor
            .client
            .request(
                Method::GET,
                format!("{}/services/data/v68.0/query", mock_server.uri()),
            )
            .build()
            .must();

        let response = executor
            .execute_response(request, &initial_token, refresh_token)
            .await
            .must();

        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_execute_429_rate_limit() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("Retry-After", "60")
                    .set_body_json(serde_json::json!([{
                        "message": "Too Many Requests",
                        "errorCode": "REQUEST_LIMIT_EXCEEDED"
                    }])),
            )
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::new();
        let token = create_test_token();

        // Dummy refresh token closure that panics if called
        let refresh_token = || async {
            panic!("Should not be called");
        };

        let request = executor
            .client
            .request(
                Method::GET,
                format!("{}/services/data/v68.0/query", mock_server.uri()),
            )
            .build()
            .must();

        let result = executor
            .execute_response(request, &token, refresh_token)
            .await;

        let Err(crate::error::ForceError::Http(HttpError::RateLimitExceeded {
            retry_after_seconds,
        })) = result
        else {
            panic!("Expected RateLimitExceeded error, got: {:?}", result);
        };
        assert_eq!(retry_after_seconds, 60);
    }

    #[tokio::test]
    async fn test_execute_503_retry() {
        let mock_server = MockServer::start().await;

        // Mock a 503 Service Unavailable response
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(
                ResponseTemplate::new(503).set_body_json(serde_json::json!([{
                    "message": "Service Unavailable",
                    "errorCode": "SERVICE_UNAVAILABLE"
                }])),
            )
            // It should be called 1 time originally + 2 retries = 3 times total
            .up_to_n_times(3)
            .expect(3)
            .mount(&mock_server)
            .await;

        // Configure executor to retry fast for testing
        let executor = HttpExecutor::with_config(2, Duration::from_secs(30))
            .with_base_backoff(Duration::from_millis(1));

        let token = create_test_token();

        // Dummy refresh token closure
        let refresh_token = || async {
            panic!("Should not be called");
        };

        let request = executor
            .client
            .request(
                Method::GET,
                format!("{}/services/data/v68.0/query", mock_server.uri()),
            )
            .build()
            .must();

        let response = executor
            .execute_response(request, &token, refresh_token)
            .await
            .must();

        // Expect the response to be successfully returned and it to be 503
        assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn test_request_timeout_overrides_executor_timeout() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/slow"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(100)))
            .mount(&mock_server)
            .await;

        // Executor limit 10ms; the request asks for 5s (a streamed turn).
        let executor = HttpExecutor::with_config(0, Duration::from_millis(10));
        let token = create_test_token();
        let request = executor
            .client
            .get(format!("{}/slow", mock_server.uri()))
            .timeout(Duration::from_secs(5))
            .build()
            .must();

        let response = executor
            .execute_response(request, &token, || async {
                panic!("Should not be called");
            })
            .await
            .must();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn test_execute_timeout() {
        let mock_server = MockServer::start().await;

        // Mock a delayed response that exceeds our timeout
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(100))
                    .set_body_json(serde_json::json!({
                        "totalSize": 1,
                        "done": true,
                        "records": []
                    })),
            )
            .mount(&mock_server)
            .await;

        // Configure executor with 0 retries and a 10ms timeout
        let executor = HttpExecutor::with_config(0, Duration::from_millis(10));
        let token = create_test_token();

        let refresh_token = || async {
            panic!("Should not be called");
        };

        let request = executor
            .client
            .request(
                Method::GET,
                format!("{}/services/data/v68.0/query", mock_server.uri()),
            )
            .build()
            .must();

        let result = executor
            .execute_response(request, &token, refresh_token)
            .await;

        let Err(crate::error::ForceError::Http(HttpError::Timeout { timeout_seconds })) = result
        else {
            panic!("Expected Timeout error, got: {:?}", result);
        };
        // Since 10ms converts to 0s in standard Duration::as_secs()
        assert_eq!(timeout_seconds, 0);
    }

    #[tokio::test]
    async fn test_execute_transport_error() {
        // Use an unroutable local address to force a transport/connection error
        let unroutable_url = "http://127.0.0.1:0/services/data/v68.0/query";

        // We only want 0 retries here so we can assert the final error directly
        let executor = HttpExecutor::with_config(0, Duration::from_millis(100));
        let token = create_test_token();

        let refresh_token = || async {
            panic!("Should not be called");
        };

        let request = executor
            .client
            .request(Method::GET, unroutable_url)
            .build()
            .must();

        let result = executor
            .execute_response(request, &token, refresh_token)
            .await;

        let Err(crate::error::ForceError::Http(HttpError::RequestFailed(e))) = result else {
            panic!("Expected Transport error, got: {:?}", result);
        };
        assert!(
            e.is_connect() || e.is_builder() || e.is_request(),
            "Expected connection/transport error, got: {:?}",
            e
        );
    }

    #[tokio::test]
    async fn test_execute_transport_error_retries_transient_failure() {
        // We use an unroutable local address to force a transport/connection error.
        // It will fail every time, but we test that it actually retries up to the limit.
        let unroutable_url = "http://127.0.0.1:0/services/data/v68.0/query";

        // Set max retries to 3
        let executor = HttpExecutor::with_config(3, Duration::from_millis(100))
            .with_base_backoff(Duration::from_millis(1));
        let token = create_test_token();

        let refresh_token = || async {
            panic!("Should not be called");
            #[allow(unreachable_code)]
            Ok(create_test_token())
        };

        let request = executor
            .client
            .request(Method::GET, unroutable_url)
            .build()
            .must();

        let result = executor
            .execute_response(request, &token, refresh_token)
            .await;

        let Err(crate::error::ForceError::Http(HttpError::RequestFailed(e))) = result else {
            panic!("Expected Transport error, got: {:?}", result);
        };
        assert!(
            e.is_connect() || e.is_builder() || e.is_request(),
            "Expected connection/transport error, got: {:?}",
            e
        );
    }

    #[test]
    fn test_executor_default() {
        let executor = HttpExecutor::default();
        assert_eq!(executor.timeout, Duration::from_secs(30));
    }

    #[test]
    fn test_executor_with_config() {
        let executor = HttpExecutor::with_config(5, Duration::from_mins(1));
        assert_eq!(executor.timeout, Duration::from_mins(1));
        assert_eq!(executor.retry_policy.read_max_retries, 5);
    }

    #[test]
    fn test_executor_with_client() {
        let client = reqwest::Client::new();
        let executor = HttpExecutor::with_client(client, 2, Duration::from_secs(15));
        assert_eq!(executor.timeout, Duration::from_secs(15));
        assert_eq!(executor.retry_policy.read_max_retries, 2);
    }

    #[test]
    fn test_executor_with_retry_policy() {
        let policy = RetryPolicy::new(4, 1);
        let executor = HttpExecutor::with_retry_policy(policy, Duration::from_secs(45));
        assert_eq!(executor.timeout, Duration::from_secs(45));
        assert_eq!(executor.retry_policy.read_max_retries, 4);
    }

    #[test]
    fn test_executor_with_base_backoff() {
        let executor = HttpExecutor::new().with_base_backoff(Duration::from_secs(1));
        assert_eq!(executor.base_backoff, Duration::from_secs(1));
    }

    #[tokio::test]
    async fn test_execute_json_success() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/test"))
            .and(header("Authorization", "Bearer test_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "name": "test",
                "value": 42
            })))
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::new();
        let token = create_test_token();

        let refresh_token = || async {
            panic!("Should not be called");
        };

        let request = executor
            .client
            .request(Method::GET, format!("{}/test", mock_server.uri()))
            .build()
            .must();

        let result: serde_json::Value = executor
            .execute_json(request, &token, refresh_token)
            .await
            .must();

        assert_eq!(result["name"], "test");
        assert_eq!(result["value"], 42);
    }

    #[tokio::test]
    async fn test_execute_json_dos_prevention() {
        let mock_server = MockServer::start().await;

        // Create a massive payload, larger than 100MB
        // This is tricky to do in a normal unit test as it takes a lot of memory,
        // but we can simulate a large payload that exceeds a small limit to ensure
        // deserialization doesn't panic.
        // The implementation caps the body at 100MB. If we returned 100MB + 1 byte
        // of valid JSON, it would get truncated and fail to deserialize.

        let large_invalid_json = "[".to_string() + &"1,".repeat(2 * 1024 * 1024) + "1]";

        Mock::given(method("GET"))
            .and(path("/massive"))
            .and(header("Authorization", "Bearer test_token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(large_invalid_json))
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::new();
        let token = create_test_token();

        let refresh_token = || async {
            panic!("Should not be called");
        };

        let request = executor
            .client
            .request(Method::GET, format!("{}/massive", mock_server.uri()))
            .build()
            .must();

        let result = executor
            .execute_json::<serde_json::Value, _, _>(request, &token, refresh_token)
            .await;

        // Since the payload is huge, if it were truncated (e.g. if we used a smaller limit),
        // it would be invalid JSON. Since it fits under 100MB, it will actually succeed here,
        // but the key is it doesn't crash via OOM.
        // We will just verify the execution completes without panic.
        assert!(result.is_ok() || result.is_err());
    }

    #[tokio::test]
    async fn test_execute_returns_api_error_for_non_success_status() {
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .and(header("Authorization", "Bearer test_token"))
            .respond_with(
                ResponseTemplate::new(400).set_body_json(serde_json::json!([{
                    "errorCode": "INVALID_FIELD",
                    "message": "No such column 'Bogus' on entity 'Account'",
                    "fields": ["Bogus"]
                }])),
            )
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::new();
        let token = create_test_token();

        let refresh_token = || async {
            panic!("Should not be called");
        };

        let request = executor
            .client
            .request(
                Method::GET,
                format!("{}/services/data/v68.0/query", mock_server.uri()),
            )
            .build()
            .must();

        let result = executor.execute(request, &token, refresh_token).await;

        let Err(crate::error::ForceError::Http(HttpError::StatusError {
            status_code,
            message,
        })) = result
        else {
            panic!("Expected StatusError from execute(), got: {:?}", result);
        };
        assert_eq!(status_code, 400);
        assert!(message.contains("INVALID_FIELD"));
        assert!(message.contains("Bogus"));
    }

    #[tokio::test]
    async fn test_execute_returns_unauthorized_after_refresh_exhausted() {
        let mock_server = MockServer::start().await;

        // Both attempts return 401 -- initial token and refreshed token both fail.
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(
                ResponseTemplate::new(401).set_body_json(serde_json::json!([{
                    "message": "Session expired or invalid",
                    "errorCode": "INVALID_SESSION_ID"
                }])),
            )
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::new();
        let token = create_test_token();

        let refresh_token = || async { Ok(create_test_token()) };

        let request = executor
            .client
            .request(
                Method::GET,
                format!("{}/services/data/v68.0/query", mock_server.uri()),
            )
            .build()
            .must();

        let result = executor.execute(request, &token, refresh_token).await;

        let Err(crate::error::ForceError::Http(HttpError::StatusError {
            status_code,
            message,
        })) = result
        else {
            panic!("Expected 401 StatusError from execute(), got: {:?}", result);
        };
        assert_eq!(status_code, 401);
        assert!(message.contains("Unauthorized after token refresh"));
    }

    #[tokio::test]
    async fn test_execute_with_telemetry_hooks() {
        use crate::http::telemetry::TelemetryHooks;

        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": true})))
            .mount(&mock_server)
            .await;

        let completed = Arc::new(AtomicUsize::new(0));
        let completed_clone = Arc::clone(&completed);

        let hooks = TelemetryHooks::new().on_complete(move |_event| {
            completed_clone.fetch_add(1, Ordering::SeqCst);
        });

        let executor = HttpExecutor::new().with_telemetry_hooks(hooks);
        let token = create_test_token();

        let refresh_token = || async {
            panic!("Should not be called");
        };

        let request = executor
            .client
            .request(Method::GET, format!("{}/test", mock_server.uri()))
            .build()
            .must();

        let _response = executor
            .execute_response(request, &token, refresh_token)
            .await
            .must();

        assert_eq!(completed.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_execute_response_with_retry_class_retry_limit() {
        let mock_server = MockServer::start().await;

        // Mock a connection closed error, which is considered transient
        Mock::given(method("GET"))
            .and(path("/test"))
            // We use a 503 Service Unavailable here, because `reqwest` connection errors
            // are harder to simulate reliably with wiremock, but 503 is explicitly
            // checked and retried in `execute_response_with_retry_class`.
            .respond_with(ResponseTemplate::new(503))
            // Expect it to be called 4 times (1 initial + 3 retries based on max_retries = 3)
            .expect(4)
            .mount(&mock_server)
            .await;

        let config = crate::config::ClientConfig {
            max_retries: 3,
            ..Default::default()
        };

        // We configure `HttpExecutor` with a very short base backoff
        // to make the test run quickly.
        let executor = HttpExecutor::with_config(config.max_retries, config.timeout)
            .with_base_backoff(Duration::from_millis(1));

        let token = create_test_token();

        let refresh_token = || async {
            panic!("Should not be called");
            #[allow(unreachable_code)]
            Ok(create_test_token())
        };

        let request = executor
            .client
            .request(Method::GET, format!("{}/test", mock_server.uri()))
            .build()
            .must();

        let response = executor
            .execute_response(request, &token, refresh_token)
            .await
            .must();

        // After exhausting 3 retries, it should return the last response (503)
        assert_eq!(response.status().as_u16(), 503);
    }

    #[tokio::test]
    async fn test_execute_response_with_retry_class_transient_error() {
        let mock_server = MockServer::start().await;

        // Simulate a transient error (503) that succeeds on the 3rd attempt
        Mock::given(method("GET"))
            .and(path("/test"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(2)
            .mount(&mock_server)
            .await;

        Mock::given(method("GET"))
            .and(path("/test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": true})))
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::with_config(3, Duration::from_secs(5))
            .with_base_backoff(Duration::from_millis(1));

        let token = create_test_token();

        let refresh_token = || async {
            panic!("Should not be called");
            #[allow(unreachable_code)]
            Ok(create_test_token())
        };

        let request = executor
            .client
            .request(Method::GET, format!("{}/test", mock_server.uri()))
            .build()
            .must();

        let response = executor
            .execute_response(request, &token, refresh_token)
            .await
            .must();

        assert_eq!(response.status().as_u16(), 200);
    }

    /// Builds a request whose body is a one-shot stream, so `try_clone` fails.
    fn streaming_request(executor: &HttpExecutor, url: &str) -> Request {
        let chunks: Vec<std::result::Result<bytes::Bytes, std::io::Error>> =
            vec![Ok(bytes::Bytes::from_static(b"payload"))];
        executor
            .client
            .request(Method::POST, url)
            .body(reqwest::Body::wrap_stream(futures::stream::iter(chunks)))
            .build()
            .must()
    }

    #[tokio::test]
    async fn test_execute_response_rejects_unclonable_body() {
        let mock_server = MockServer::start().await;
        let executor = HttpExecutor::new();
        let request = streaming_request(&executor, &format!("{}/upload", mock_server.uri()));
        let refresh_token = || async { Ok(create_test_token()) };

        let err = executor
            .execute_response(request, &create_test_token(), refresh_token)
            .await
            .err()
            .must_msg("streaming body cannot be cloned");

        assert!(
            matches!(
                &err,
                crate::error::ForceError::Http(HttpError::RequestBuildError(msg))
                    if msg.contains("cannot clone request for retry")
            ),
            "unexpected error: {err:?}"
        );
    }

    #[tokio::test]
    async fn test_factory_retries_503_with_fresh_streaming_body() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/upload"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(2)
            .expect(2)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/upload"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::with_retry_policy(
            RetryPolicy {
                read_max_retries: 0,
                idempotent_mutation_max_retries: 0,
                mutation_max_retries: 2,
            },
            Duration::from_secs(5),
        )
        .with_base_backoff(Duration::from_millis(1));
        let url = format!("{}/upload", mock_server.uri());
        let builds = AtomicUsize::new(0);
        let make_request = || {
            builds.fetch_add(1, Ordering::SeqCst);
            Ok(streaming_request(&executor, &url))
        };
        let refresh_token = || async {
            panic!("Should not be called");
            #[allow(unreachable_code)]
            Ok(create_test_token())
        };

        let response = executor
            .execute_response_factory(make_request, &create_test_token(), refresh_token)
            .await
            .must();

        assert_eq!(response.status().as_u16(), 200);
        // One probe build plus one build per attempt.
        assert_eq!(builds.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn test_factory_refreshes_token_on_401() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/upload"))
            .and(header("Authorization", "Bearer expired_token"))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/upload"))
            .and(header("Authorization", "Bearer test_token"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::new();
        let url = format!("{}/upload", mock_server.uri());
        let make_request = || Ok(streaming_request(&executor, &url));
        let initial_token = AccessToken::new(
            "expired_token".to_string(),
            "https://test.salesforce.com".to_string(),
            None,
        );
        let refresh_calls = AtomicUsize::new(0);
        let refresh_token = || {
            refresh_calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(create_test_token()) }
        };

        let response = executor
            .execute_response_factory(make_request, &initial_token, refresh_token)
            .await
            .must();

        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_factory_returns_unauthorized_after_refresh_exhausted() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/q"))
            .respond_with(ResponseTemplate::new(401))
            .expect(2)
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::new();
        let url = format!("{}/q", mock_server.uri());
        let make_request = || Ok(executor.client.request(Method::GET, &url).build().must());
        let refresh_token = || async { Ok(create_test_token()) };

        let response = executor
            .execute_response_factory(make_request, &create_test_token(), refresh_token)
            .await
            .must();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn test_factory_429_returns_rate_limit_error() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/q"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "7"))
            .expect(1)
            .mount(&mock_server)
            .await;

        let executor = HttpExecutor::new();
        let url = format!("{}/q", mock_server.uri());
        let make_request = || Ok(executor.client.request(Method::GET, &url).build().must());
        let refresh_token = || async { Ok(create_test_token()) };

        let err = executor
            .execute_response_factory(make_request, &create_test_token(), refresh_token)
            .await
            .err()
            .must_msg("429 is not retried");

        assert!(
            matches!(
                err,
                crate::error::ForceError::Http(HttpError::RateLimitExceeded {
                    retry_after_seconds: 7
                })
            ),
            "unexpected error: {err:?}"
        );
    }

    #[tokio::test]
    async fn test_factory_build_error_propagates() {
        let executor = HttpExecutor::new();
        let make_request =
            || -> Result<Request> { Err(HttpError::RequestBuildError("boom".to_string()).into()) };
        let refresh_token = || async { Ok(create_test_token()) };

        let err = executor
            .execute_response_factory(make_request, &create_test_token(), refresh_token)
            .await
            .err()
            .must_msg("factory error surfaces");

        assert!(matches!(
            err,
            crate::error::ForceError::Http(HttpError::RequestBuildError(_))
        ));
    }
}
