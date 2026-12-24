//! Shared session state for Salesforce API clients.
//!
//! This module contains the `Session` struct which holds the core state:
//! - Client configuration
//! - HTTP client
//! - Authentication token manager
//!
//! It acts as the "Context" for all API operations, ensuring they share
//! the same authentication and configuration.

use crate::auth::token_manager::TokenManager;
use crate::config::ClientConfig;
use crate::http::HttpExecutor;
use crate::http::RequestRetryClass;
use serde::de::DeserializeOwned;
use std::sync::Arc;

/// Shared session state across cloned clients.
///
/// This is generic over the authenticator type to avoid trait object overhead.
#[derive(Debug, Clone)]
pub struct Session<A: crate::auth::authenticator::Authenticator> {
    /// Client configuration.
    pub(crate) config: ClientConfig,
    /// HTTP client for making requests.
    pub(crate) http_client: reqwest::Client,
    /// Shared HTTP executor for auth/retry/timeout middleware.
    pub(crate) http_executor: HttpExecutor,
    /// Token manager for automatic token refresh (wrapped in Arc for cloning).
    pub(crate) token_manager: Arc<TokenManager<A>>,
    /// Latest SOAP `LimitInfoHeader`, shared by the client's SOAP handlers.
    #[cfg(feature = "soap")]
    pub(crate) soap_limit_info: crate::api::soap::LimitInfoCell,
}

impl<A: crate::auth::authenticator::Authenticator> Session<A> {
    /// Returns the token manager for this session.
    ///
    /// Extension crates (e.g. `force-pubsub`) use this to obtain fresh access
    /// tokens without duplicating authentication logic.
    #[must_use]
    pub fn token_manager(&self) -> &Arc<TokenManager<A>> {
        &self.token_manager
    }

    /// Executes a request through the shared middleware pipeline.
    pub(crate) async fn execute_request(
        &self,
        request: reqwest::Request,
    ) -> crate::error::Result<reqwest::Response> {
        let token = self.token_manager.get_token_arc().await?;
        let token_manager = Arc::clone(&self.token_manager);
        self.http_executor
            .execute_response(request, &token, move || {
                let token_manager = Arc::clone(&token_manager);
                async move { token_manager.force_refresh().await }
            })
            .await
    }
    /// Executes a request built fresh on each attempt through the shared middleware.
    ///
    /// Use this for requests with non-clonable bodies (streaming / multipart),
    /// where [`execute_request`](Self::execute_request) cannot retry because
    /// `Request::try_clone` returns `None`. The `make_request` closure rebuilds
    /// the request (and its body) on every attempt; the executor injects auth and
    /// applies the same 401-refresh, 429, 503, and transient-failure handling.
    #[cfg(feature = "files")]
    pub(crate) async fn execute_request_factory<MK>(
        &self,
        make_request: MK,
    ) -> crate::error::Result<reqwest::Response>
    where
        MK: Fn() -> crate::error::Result<reqwest::Request>,
    {
        let token = self.token_manager.get_token_arc().await?;
        let token_manager = Arc::clone(&self.token_manager);
        self.http_executor
            .execute_response_factory(make_request, &token, move || {
                let token_manager = Arc::clone(&token_manager);
                async move { token_manager.force_refresh().await }
            })
            .await
    }

    /// Returns the instance URL from the current authentication token.
    pub(crate) async fn instance_url(&self) -> crate::error::Result<String> {
        let token = self.token_manager.get_token_arc().await?;
        Ok(token.instance_url().to_string())
    }

    /// Executes a request with an explicit retry class override.
    pub(crate) async fn execute_request_with_retry_class(
        &self,
        request: reqwest::Request,
        retry_class: RequestRetryClass,
    ) -> crate::error::Result<reqwest::Response> {
        let token = self.token_manager.get_token_arc().await?;
        let token_manager = Arc::clone(&self.token_manager);
        self.http_executor
            .execute_response_with_retry_class(
                request,
                &token,
                move || {
                    let token_manager = Arc::clone(&token_manager);
                    async move { token_manager.force_refresh().await }
                },
                retry_class,
            )
            .await
    }

    /// Executes a request and checks for success, returning the response if successful.
    ///
    /// This helper standardizes the pattern of:
    /// 1. Executing the request via `execute_request`
    /// 2. Checking `response.status().is_success()`
    /// 3. Converting non-success responses to `ForceError`
    pub(crate) async fn execute_and_check_success(
        &self,
        request: reqwest::Request,
        fallback_error_message: &str,
    ) -> crate::error::Result<reqwest::Response> {
        let response = self.execute_request(request).await?;

        if !response.status().is_success() {
            return Err(
                crate::http::response_to_force_error(response, fallback_error_message).await,
            );
        }

        Ok(response)
    }

    /// Executes a request, checks for success, and deserializes the JSON response.
    ///
    /// This helper standardizes the pattern of:
    /// 1. Executing the request via `execute_request`
    /// 2. Checking `response.status().is_success()`
    /// 3. Converting non-success responses to `ForceError`
    /// 4. Deserializing success responses to `T`
    pub(crate) async fn send_request_and_decode<T: DeserializeOwned>(
        &self,
        request: reqwest::Request,
        fallback_error_message: &str,
    ) -> crate::error::Result<T> {
        let response = self
            .execute_and_check_success(request, fallback_error_message)
            .await?;
        Self::decode(response).await
    }

    /// Like [`send_request_and_decode`](Self::send_request_and_decode), for a request
    /// that must not run twice, whatever its HTTP method.
    ///
    /// A `GET` is otherwise sent again after a 503, a timeout or a network error.
    #[cfg(feature = "tooling")]
    pub(crate) async fn send_mutation_and_decode<T: DeserializeOwned>(
        &self,
        request: reqwest::Request,
        fallback_error_message: &str,
    ) -> crate::error::Result<T> {
        let response = self
            .execute_request_with_retry_class(request, RequestRetryClass::Mutation)
            .await?;
        if !response.status().is_success() {
            return Err(
                crate::http::response_to_force_error(response, fallback_error_message).await,
            );
        }
        Self::decode(response).await
    }

    async fn decode<T: DeserializeOwned>(response: reqwest::Response) -> crate::error::Result<T> {
        let bytes = crate::http::error::read_capped_body_bytes(response, 100 * 1024 * 1024).await?;
        serde_json::from_slice::<T>(&bytes)
            .map_err(crate::error::SerializationError::from)
            .map_err(Into::into)
    }

    /// Resolves a path to a full Apex REST URL.
    ///
    /// Constructs: `{instance_url}/services/apexrest/{path}`
    ///
    /// Unlike [`resolve_url`](Self::resolve_url), this does **not** include the
    /// API version in the path, because Apex REST endpoints are version-less.
    ///
    /// ⚡ **Performance:** Bypasses `format!` and `std::fmt` overhead by pre-allocating
    /// a string with exact capacity and pushing directly. This avoids string allocation
    /// bottlenecks on high-throughput API routing paths.
    #[cfg(feature = "apex_rest")]
    pub(crate) async fn resolve_apex_rest_url(&self, path: &str) -> crate::error::Result<String> {
        let token = self.token_manager.get_token_arc().await?;
        let instance_url = token.instance_url();
        let clean_path = path.trim_start_matches('/');

        let path_prefix = "/services/apexrest";

        if clean_path.is_empty() {
            let mut out = String::with_capacity(instance_url.len() + path_prefix.len());
            out.push_str(instance_url);
            out.push_str(path_prefix);
            Ok(out)
        } else {
            let mut out = String::with_capacity(
                instance_url.len() + path_prefix.len() + 1 + clean_path.len(),
            );
            out.push_str(instance_url);
            out.push_str(path_prefix);
            out.push('/');
            out.push_str(clean_path);
            Ok(out)
        }
    }

    /// Resolves a path to a full Salesforce API URL.
    ///
    /// Constructs: `{instance_url}/services/data/{api_version}/{path}`
    ///
    /// ⚡ **Performance:** Bypasses `format!` and `std::fmt` overhead by pre-allocating
    /// a string with exact capacity and pushing directly. This avoids string allocation
    /// bottlenecks on high-throughput API routing paths.
    pub(crate) async fn resolve_url(&self, path: &str) -> crate::error::Result<String> {
        let token = self.token_manager.get_token_arc().await?;
        let instance_url = token.instance_url();
        // Handle empty path or path starting with slash
        let clean_path = path.trim_start_matches('/');

        let path_prefix = "/services/data/";
        let api_version = self.config.api_version.to_string();

        if clean_path.is_empty() {
            let mut out =
                String::with_capacity(instance_url.len() + path_prefix.len() + api_version.len());
            out.push_str(instance_url);
            out.push_str(path_prefix);
            out.push_str(&api_version);
            Ok(out)
        } else {
            let mut out = String::with_capacity(
                instance_url.len() + path_prefix.len() + api_version.len() + 1 + clean_path.len(),
            );
            out.push_str(instance_url);
            out.push_str(path_prefix);
            out.push_str(&api_version);
            out.push('/');
            out.push_str(clean_path);
            Ok(out)
        }
    }

    /// Creates a GET request builder for the given URL.
    pub(crate) fn get(&self, url: &str) -> reqwest::RequestBuilder {
        self.http_client.get(url)
    }

    /// Creates a POST request builder for the given URL.
    pub(crate) fn post(&self, url: &str) -> reqwest::RequestBuilder {
        self.http_client.post(url)
    }

    /// Creates a PATCH request builder for the given URL.
    pub(crate) fn patch(&self, url: &str) -> reqwest::RequestBuilder {
        self.http_client.patch(url)
    }

    /// Creates a DELETE request builder for the given URL.
    pub(crate) fn delete(&self, url: &str) -> reqwest::RequestBuilder {
        self.http_client.delete(url)
    }

    /// Creates a PUT request builder for the given URL.
    pub(crate) fn put(&self, url: &str) -> reqwest::RequestBuilder {
        self.http_client.put(url)
    }

    /// Creates a request builder for the given HTTP method and URL.
    pub(crate) fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        self.http_client.request(method, url)
    }
}

#[cfg(test)]
mod tests {
    use crate::client::ForceClientBuilder;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::Must;

    const INSTANCE: &str = "https://test.salesforce.com";

    async fn session() -> std::sync::Arc<super::Session<MockAuthenticator>> {
        ForceClientBuilder::new()
            .authenticate(MockAuthenticator::new("token", INSTANCE))
            .build()
            .await
            .must()
            .session()
    }

    #[tokio::test]
    async fn resolve_url_empty_path_is_version_root_without_trailing_slash() {
        let session = session().await;
        let url = session.resolve_url("").await.must();
        assert_eq!(url, format!("{INSTANCE}/services/data/v68.0"));
        // Slashes only is the same as empty.
        assert_eq!(session.resolve_url("/").await.must(), url);
        assert_eq!(session.resolve_url("///").await.must(), url);
    }

    #[tokio::test]
    async fn resolve_url_strips_every_leading_slash() {
        let session = session().await;
        let expected = format!("{INSTANCE}/services/data/v68.0/sobjects/Account");
        for path in [
            "sobjects/Account",
            "/sobjects/Account",
            "//sobjects/Account",
        ] {
            assert_eq!(session.resolve_url(path).await.must(), expected, "{path:?}");
        }
    }

    #[tokio::test]
    async fn resolve_url_keeps_trailing_slash_and_query() {
        let session = session().await;
        assert_eq!(
            session.resolve_url("query/?q=SELECT+Id").await.must(),
            format!("{INSTANCE}/services/data/v68.0/query/?q=SELECT+Id")
        );
    }

    #[cfg(feature = "apex_rest")]
    #[tokio::test]
    async fn resolve_apex_rest_url_handles_empty_and_slash_only_paths() {
        let session = session().await;
        let root = format!("{INSTANCE}/services/apexrest");
        assert_eq!(session.resolve_apex_rest_url("").await.must(), root);
        assert_eq!(session.resolve_apex_rest_url("/").await.must(), root);
        assert_eq!(
            session.resolve_apex_rest_url("//MyService/v1").await.must(),
            format!("{root}/MyService/v1")
        );
    }
}
