//! Prompt Template generations (Einstein Prompt Builder, Connect REST).
//!
//! Runs a Prompt Builder template on the org:
//! `POST /services/data/vXX.X/einstein/prompt-templates/{apiName}/generations`.
//! The template resolves its merge fields from your inputs, then the
//! Einstein Trust Layer sends the prompt to the template's model.
//!
//! # Feature Flag
//!
//! ```toml
//! [dependencies]
//! force = { version = "...", features = ["prompt_templates"] }
//! ```
//!
//! # Usage
//!
//! ```no_run
//! # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> Result<(), Box<dyn std::error::Error>> {
//! use force::api::prompt_templates::PromptTemplateRequest;
//!
//! let request = PromptTemplateRequest::new().record_input("Account", "001000000000001AAA");
//! let response = client.prompt_templates().generate("Welcome_Email", &request).await?;
//! println!("{:?}", response.text());
//! # Ok(())
//! # }
//! ```

pub(crate) mod types;

pub use types::{
    CitationMode, PromptAdditionalConfig, PromptGeneration, PromptGenerationError,
    PromptInputParams, PromptTemplateRequest, PromptTemplateResponse, WrappedValue,
};

use crate::error::{ForceError, HttpError, Result};
use std::sync::Arc;

/// Handler for Prompt Template generations.
///
/// Obtain one from
/// [`ForceClient::prompt_templates`](crate::client::ForceClient::prompt_templates).
#[derive(Debug)]
pub struct PromptTemplatesHandler<A: crate::auth::Authenticator> {
    inner: Arc<crate::session::Session<A>>,
}

impl<A: crate::auth::Authenticator> Clone for PromptTemplatesHandler<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// Checks a template API name (`Welcome_Email`, `ns__Welcome_Email`).
fn validate_template_name(name: &str) -> Result<()> {
    let valid = name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(ForceError::InvalidInput(format!(
            "prompt template API name must be letters, digits and underscores: {name:?}"
        )))
    }
}

impl<A: crate::auth::Authenticator> PromptTemplatesHandler<A> {
    #[must_use]
    pub(crate) const fn new(inner: Arc<crate::session::Session<A>>) -> Self {
        Self { inner }
    }

    /// Runs the active version of a template.
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for an invalid template name
    /// (no request is sent), or an error if the request fails.
    pub async fn generate(
        &self,
        template_api_name: &str,
        request: &PromptTemplateRequest,
    ) -> Result<PromptTemplateResponse> {
        self.send(template_api_name, None, request).await
    }

    /// Runs a specific template version (`versionId` query parameter).
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for an invalid template name or
    /// a version ID that is not alphanumeric, or an error if the request fails.
    pub async fn generate_version(
        &self,
        template_api_name: &str,
        version_id: &str,
        request: &PromptTemplateRequest,
    ) -> Result<PromptTemplateResponse> {
        if version_id.is_empty() || !version_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(ForceError::InvalidInput(format!(
                "prompt template version ID must be alphanumeric: {version_id:?}"
            )));
        }
        self.send(template_api_name, Some(version_id), request)
            .await
    }

    async fn send(
        &self,
        template_api_name: &str,
        version_id: Option<&str>,
        request: &PromptTemplateRequest,
    ) -> Result<PromptTemplateResponse> {
        validate_template_name(template_api_name)?;
        let url = self
            .inner
            .resolve_url(&format!(
                "einstein/prompt-templates/{template_api_name}/generations"
            ))
            .await?;
        let mut builder = self.inner.post(&url).json(request);
        if let Some(version_id) = version_id {
            builder = builder.query(&[("versionId", version_id)]);
        }
        let http_request = builder.build().map_err(HttpError::from)?;
        self.inner
            .send_request_and_decode(http_request, "Prompt template generation failed")
            .await
    }
}

#[cfg(all(test, feature = "mock"))]
mod tests {
    use super::*;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::Must;
    use serde_json::json;
    use wiremock::matchers::{body_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const GENERATIONS: &str =
        "/services/data/v68.0/einstein/prompt-templates/Welcome_Email/generations";

    async fn setup() -> (MockServer, crate::client::ForceClient<MockAuthenticator>) {
        let server = MockServer::start().await;
        let auth = MockAuthenticator::new("test_token", &server.uri());
        let client = crate::client::builder()
            .authenticate(auth)
            .build()
            .await
            .must();
        (server, client)
    }

    #[tokio::test]
    async fn generate_posts_inputs_and_reads_the_generation() {
        let (server, client) = setup().await;
        Mock::given(method("POST"))
            .and(path(GENERATIONS))
            .and(body_json(json!({
                "isPreview": false,
                "inputParams": {"valueMap": {
                    "Input:Account": {"value": {"id": "001000000000001AAA"}}
                }}
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "generations": [{"text": "Welcome, Acme!", "responseId": "r1"}],
                "prompt": "Write a welcome email to Acme",
                "promptTemplateDevName": "Welcome_Email",
                "requestId": "req-1"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let request = PromptTemplateRequest::new().record_input("Account", "001000000000001AAA");
        let response = client
            .prompt_templates()
            .generate("Welcome_Email", &request)
            .await
            .must();
        assert_eq!(response.text(), Some("Welcome, Acme!"));
        assert_eq!(response.request_id.as_deref(), Some("req-1"));
    }

    #[tokio::test]
    async fn generate_version_sends_the_version_id() {
        let (server, client) = setup().await;
        Mock::given(method("POST"))
            .and(path(GENERATIONS))
            .and(query_param("versionId", "0hf000000000001AAA"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "generations": [], "prompt": "resolved"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let response = client
            .prompt_templates()
            .generate_version(
                "Welcome_Email",
                "0hf000000000001AAA",
                &PromptTemplateRequest::new().preview(),
            )
            .await
            .must();
        assert_eq!(response.prompt.as_deref(), Some("resolved"));
        assert_eq!(response.text(), None);
    }

    #[tokio::test]
    async fn invalid_names_send_no_request() {
        let (server, client) = setup().await;
        let handler = client.prompt_templates();
        let request = PromptTemplateRequest::new();
        for name in ["", "1abc", "a/b", "../x", "a b"] {
            assert!(matches!(
                handler.generate(name, &request).await,
                Err(ForceError::InvalidInput(_))
            ));
        }
        assert!(matches!(
            handler
                .generate_version("Welcome_Email", "0hf/../x", &request)
                .await,
            Err(ForceError::InvalidInput(_))
        ));
        assert!(
            server
                .received_requests()
                .await
                .unwrap_or_default()
                .is_empty()
        );
        assert!(format!("{:?}", handler.clone()).contains("PromptTemplatesHandler"));
    }

    #[tokio::test]
    async fn errors_are_mapped() {
        let (server, client) = setup().await;
        Mock::given(method("POST"))
            .and(path(GENERATIONS))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!([
                {"errorCode": "NOT_FOUND", "message": "template not found"}
            ])))
            .mount(&server)
            .await;
        let result = client
            .prompt_templates()
            .generate("Welcome_Email", &PromptTemplateRequest::new())
            .await;
        assert!(result.is_err());
    }
}
