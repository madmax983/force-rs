//! Authentication for Salesforce APIs.
//!
//! This module provides traits and implementations for various OAuth 2.0 flows
//! supported by Salesforce, including:
//!
//! - Client Credentials (machine-to-machine)
//! - JWT Bearer (server-to-server with certificates)
//! - SAML Bearer Assertion (exchange an IdP-signed SAML assertion)
//! - Authorization Code + PKCE (interactive/browser-based clients)
//! - Device Flow (headless CLIs and devices: user code + verification URL)
//! - Username-Password (legacy, not recommended)
//! - Refresh Token (session extension)
//!
//! # Features
//!
//! - `jwt`: Enables JWT bearer token flow (requires `jsonwebtoken` dependency)
//! - `saml_bearer`: Enables the SAML 2.0 bearer assertion flow (RFC 7522)
//! - `device_flow`: Enables the OAuth 2.0 Device Flow
//! - `auth_code`: Enables the OAuth 2.0 Authorization Code + PKCE flow
//!   (requires `sha2` and `getrandom` dependencies)

#[cfg(feature = "auth_code")]
pub(crate) mod auth_code;
pub(crate) mod authenticator;
pub(crate) mod client_credentials;
#[cfg(feature = "data_cloud")]
pub(crate) mod data_cloud;
#[cfg(feature = "device_flow")]
pub(crate) mod device_flow;
#[cfg(feature = "dpop")]
pub mod dpop;
#[cfg(feature = "jwt")]
pub(crate) mod jwt_bearer;
#[cfg(feature = "saml_bearer")]
pub(crate) mod saml_bearer;
pub(crate) mod token;
pub(crate) mod token_manager;
#[cfg(feature = "username_password")]
pub(crate) mod username_password;

#[cfg(feature = "auth_code")]
pub use auth_code::{AuthorizationCode, AuthorizeUrlBuilder, PkceChallenge};
pub use authenticator::Authenticator;
pub use client_credentials::ClientCredentials;
#[cfg(feature = "data_cloud")]
pub use data_cloud::{DataCloudAuthenticator, DataCloudConfig};
#[cfg(feature = "device_flow")]
pub use device_flow::{DeviceAuthorization, DeviceFlow, DevicePoll};
#[cfg(feature = "dpop")]
pub use dpop::{Dpop, DpopKey};
#[cfg(feature = "jwt")]
pub use jwt_bearer::JwtBearerFlow;
#[cfg(feature = "saml_bearer")]
pub use saml_bearer::{SamlAssertion, SamlAssertionProvider, SamlBearerFlow};
pub use token::{AccessToken, TokenResponse};
pub use token_manager::TokenManager;
#[cfg(feature = "username_password")]
pub use username_password::UsernamePassword;

// ─── Shared Auth Infrastructure ──────────────────────────────────────────────

use crate::error::{AuthenticationError, ForceError, HttpError};
use serde::Deserialize;

/// Well-known Salesforce OAuth token endpoint URLs.
pub(crate) const PRODUCTION_TOKEN_URL: &str = "https://login.salesforce.com/services/oauth2/token";
pub(crate) const SANDBOX_TOKEN_URL: &str = "https://test.salesforce.com/services/oauth2/token";
/// Well-known Salesforce login base URLs (used as JWT audience).
pub(crate) const PRODUCTION_LOGIN_URL: &str = "https://login.salesforce.com";
pub(crate) const SANDBOX_LOGIN_URL: &str = "https://test.salesforce.com";

/// OAuth error response from Salesforce token endpoints.
///
/// All Salesforce OAuth flows return this structure on error.
#[derive(Debug, Deserialize)]
pub(crate) struct OAuthErrorResponse {
    pub error: String,
    pub error_description: String,
}

/// Creates a default HTTP client for authentication requests.
///
/// Shared across all authenticator implementations to ensure consistent
/// timeout and TLS configuration.
pub(crate) fn default_auth_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap_or_else(|e| panic!("Failed to create secure HTTP client: {e}"))
}

/// Joins a failed `refresh_token` grant to the failed fallback that followed it.
///
/// An authenticator that falls back to a fresh grant would otherwise report
/// only the fallback error, and the reason the refresh failed is lost. A
/// transport error of the fallback stays as it is, so it keeps its own
/// retry handling. The refresh error is still logged.
pub(crate) fn refresh_fallback_error(
    refresh_error: &ForceError,
    fallback: &str,
    fallback_error: ForceError,
) -> ForceError {
    tracing::warn!(
        refresh_error = %refresh_error,
        fallback,
        "refresh_token grant failed, and its fallback failed too"
    );
    match fallback_error {
        ForceError::Authentication(error) => {
            ForceError::Authentication(AuthenticationError::TokenRefreshFailed(format!(
                "refresh_token grant failed ({refresh_error}); {fallback} fallback failed ({error})"
            )))
        }
        other => other,
    }
}

/// Handles an OAuth error response from a Salesforce token endpoint.
///
/// Reads the capped body, attempts to parse it as an `OAuthErrorResponse`,
/// and returns the appropriate `ForceError`.
///
/// # Arguments
///
/// * `response` — The failed HTTP response
/// * `context` — Optional prefix for error messages (e.g., "Data Cloud token exchange failed")
pub(crate) async fn handle_oauth_error(
    response: reqwest::Response,
    context: Option<&str>,
) -> ForceError {
    let status = response.status();
    match crate::http::error::read_capped_body(response, 1024 * 1024).await {
        Ok(body) => oauth_error_from_body(status, body, context),
        Err(e) => ForceError::Http(e),
    }
}

/// Builds the error for a failed token-endpoint response body.
pub(crate) fn oauth_error_from_body(
    status: reqwest::StatusCode,
    body: String,
    context: Option<&str>,
) -> ForceError {
    let error_text = if body.trim().is_empty() {
        "Unknown error".to_string()
    } else {
        body
    };

    if let Ok(oauth_error) = serde_json::from_str::<OAuthErrorResponse>(&error_text) {
        let msg = match context {
            Some(ctx) => format!(
                "{ctx}: {}: {}",
                oauth_error.error, oauth_error.error_description
            ),
            None => format!("{}: {}", oauth_error.error, oauth_error.error_description),
        };
        return ForceError::Authentication(AuthenticationError::TokenRequestFailed(msg));
    }

    let message = match context {
        Some(ctx) => format!("{ctx}: {error_text}"),
        None => error_text,
    };
    ForceError::Http(HttpError::StatusError {
        status_code: status.as_u16(),
        message,
    })
}

/// The DPoP signer an authenticator holds: `Option<Dpop>` with the `dpop`
/// feature, `()` without it.
#[cfg(feature = "dpop")]
pub(crate) type DpopHandle = Option<dpop::Dpop>;
/// The DPoP signer an authenticator holds: `Option<Dpop>` with the `dpop`
/// feature, `()` without it.
#[cfg(not(feature = "dpop"))]
pub(crate) type DpopHandle = ();

/// Posts a form to a token endpoint and parses the token response.
///
/// With a DPoP signer, the request carries a proof, and a
/// `use_dpop_nonce` challenge is retried once with the server's nonce.
pub(crate) async fn request_token(
    client: &reqwest::Client,
    token_url: &str,
    params: &[(&str, &str)],
    dpop: &DpopHandle,
    context: Option<&str>,
) -> crate::error::Result<TokenResponse> {
    #[cfg(feature = "dpop")]
    if let Some(d) = dpop {
        return dpop_token_request(client, token_url, params, d, context).await;
    }
    #[cfg(not(feature = "dpop"))]
    let () = *dpop;

    let response = client
        .post(token_url)
        .form(params)
        .send()
        .await
        .map_err(|e| ForceError::Http(HttpError::RequestFailed(e)))?;
    parse_token_response(response, context).await
}

/// Reads a token-endpoint response: the token on success, else the error.
async fn parse_token_response(
    response: reqwest::Response,
    context: Option<&str>,
) -> crate::error::Result<TokenResponse> {
    if !response.status().is_success() {
        return Err(handle_oauth_error(response, context).await);
    }
    let bytes = crate::http::error::read_capped_body_bytes(response, 1024 * 1024).await?;
    serde_json::from_slice::<TokenResponse>(&bytes)
        .map_err(crate::error::SerializationError::from)
        .map_err(Into::into)
}

#[cfg(feature = "dpop")]
async fn dpop_token_request(
    client: &reqwest::Client,
    token_url: &str,
    params: &[(&str, &str)],
    dpop: &dpop::Dpop,
    context: Option<&str>,
) -> crate::error::Result<TokenResponse> {
    #[derive(Deserialize)]
    struct ErrorCode {
        error: String,
    }

    let url = reqwest::Url::parse(token_url)
        .map_err(|e| ForceError::Http(HttpError::InvalidUrl(format!("{token_url}: {e}"))))?;
    let mut retried = false;
    loop {
        let proof = dpop.proof_header(&reqwest::Method::POST, &url, None)?;
        let response = client
            .post(url.clone())
            .header(dpop::DPOP_HEADER, proof)
            .form(params)
            .send()
            .await
            .map_err(|e| ForceError::Http(HttpError::RequestFailed(e)))?;
        let got_nonce = dpop.record_nonce(&url, response.headers());
        let status = response.status();
        if status != reqwest::StatusCode::BAD_REQUEST || !got_nonce || retried {
            return parse_token_response(response, context).await;
        }
        let body = crate::http::error::read_capped_body(response, 1024 * 1024).await?;
        let is_nonce_challenge =
            serde_json::from_str::<ErrorCode>(&body).is_ok_and(|e| e.error == dpop::USE_DPOP_NONCE);
        if !is_nonce_challenge {
            return Err(oauth_error_from_body(status, body, context));
        }
        retried = true;
    }
}

#[cfg(test)]
#[cfg(feature = "mock")]
mod tests {
    use super::*;
    use crate::test_utils::must::Must;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn test_handle_oauth_error_json_without_context() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/error"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": "invalid_client",
                "error_description": "client identifier invalid"
            })))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let res = client
            .get(format!("{}/error", mock_server.uri()))
            .send()
            .await
            .must();

        let err = handle_oauth_error(res, None).await;
        let shown = err.to_string();
        assert!(
            shown.starts_with("authentication failed: OAuth token request failed: invalid_client: client identifier invalid"),
            "unexpected message: {shown}"
        );
    }

    #[tokio::test]
    async fn test_handle_oauth_error_json_with_context() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/error"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": "invalid_client",
                "error_description": "client identifier invalid"
            })))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let res = client
            .get(format!("{}/error", mock_server.uri()))
            .send()
            .await
            .must();

        let err = handle_oauth_error(res, Some("My context")).await;
        let shown = err.to_string();
        assert!(
            shown.starts_with("authentication failed: OAuth token request failed: My context: invalid_client: client identifier invalid"),
            "unexpected message: {shown}"
        );
    }

    #[tokio::test]
    async fn test_handle_oauth_error_non_json_without_context() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/error"))
            .respond_with(ResponseTemplate::new(500).set_body_string("Internal Server Error"))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let res = client
            .get(format!("{}/error", mock_server.uri()))
            .send()
            .await
            .must();

        let err = handle_oauth_error(res, None).await;
        assert_eq!(
            err.to_string(),
            "HTTP request failed: HTTP 500: Internal Server Error"
        );
    }

    #[tokio::test]
    async fn test_handle_oauth_error_non_json_with_context() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/error"))
            .respond_with(ResponseTemplate::new(500).set_body_string("Internal Server Error"))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let res = client
            .get(format!("{}/error", mock_server.uri()))
            .send()
            .await
            .must();

        let err = handle_oauth_error(res, Some("My context")).await;
        assert_eq!(
            err.to_string(),
            "HTTP request failed: HTTP 500: My context: Internal Server Error"
        );
    }

    #[tokio::test]
    async fn test_handle_oauth_error_empty_body() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/error"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let res = client
            .get(format!("{}/error", mock_server.uri()))
            .send()
            .await
            .must();

        let err = handle_oauth_error(res, None).await;
        assert_eq!(
            err.to_string(),
            "HTTP request failed: HTTP 401: Unknown error"
        );
    }

    #[tokio::test]
    async fn test_handle_oauth_error_truncates_large_body() {
        let mock_server = wiremock::MockServer::start().await;
        let large_body = "A".repeat(1024 * 1024 + 100);
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/error"))
            .respond_with(wiremock::ResponseTemplate::new(400).set_body_string(large_body))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let res = client
            .get(format!("{}/error", mock_server.uri()))
            .send()
            .await
            .must();

        let err = handle_oauth_error(res, None).await;
        assert_eq!(
            err.to_string(),
            "HTTP request failed: response payload exceeded the safety limit of 1048576 bytes"
        );
    }

    #[tokio::test]
    async fn test_handle_oauth_error_does_not_truncate_medium_body() {
        let mock_server = wiremock::MockServer::start().await;
        // Using a length of 5000 chars, which is less than 1MB but more than 2048 (mutant 1024 + 1024)
        let medium_body = "A".repeat(5000);
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/error"))
            .respond_with(wiremock::ResponseTemplate::new(400).set_body_string(medium_body.clone()))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let res = client
            .get(format!("{}/error", mock_server.uri()))
            .send()
            .await
            .must();

        let err = handle_oauth_error(res, None).await;
        assert_eq!(
            err.to_string(),
            format!("HTTP request failed: HTTP 400: {}", medium_body)
        );
    }

    #[tokio::test]
    async fn test_default_auth_http_client_timeout() {
        let mock_server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/timeout"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(31)),
            )
            .mount(&mock_server)
            .await;

        let client = default_auth_http_client();
        let result = client
            .get(format!("{}/timeout", mock_server.uri()))
            .send()
            .await;
        assert!(result.is_err());
    }

    #[test]
    fn refresh_fallback_error_keeps_a_transport_error_as_it_is() {
        let refresh = ForceError::Authentication(AuthenticationError::TokenRequestFailed(
            "invalid_grant: expired".to_owned(),
        ));
        let fallback = ForceError::Http(crate::error::HttpError::Timeout {
            timeout_seconds: 30,
        });

        let error = refresh_fallback_error(&refresh, "password", fallback);
        assert!(
            matches!(
                error,
                ForceError::Http(crate::error::HttpError::Timeout {
                    timeout_seconds: 30
                })
            ),
            "{error:?}"
        );
    }
}
