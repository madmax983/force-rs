//! Invocable Actions REST API (`/services/data/vXX.X/actions`).
//!
//! Lists, describes and invokes standard actions (such as `chatterPost`) and
//! custom actions: autolaunched flows, invocable Apex, quick actions, email
//! alerts and other types the org lists.
//!
//! One invoke call takes many inputs and returns one [`ActionResult`] per
//! input, in order. Each input succeeds or fails on its own, so check
//! `is_success` on every result.
//!
//! # Feature Flag
//!
//! ```toml
//! [dependencies]
//! force = { version = "...", features = ["invocable_actions"] }
//! ```
//!
//! # Usage
//!
//! ```no_run
//! # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//!
//! let results = client
//!     .actions()
//!     .invoke_custom("flow", "Welcome_Flow", &[json!({"AccountId": "001000000000001AAA"})])
//!     .await?;
//! for result in &results {
//!     println!("{} {:?}", result.is_success, result.output_values);
//! }
//! # Ok(())
//! # }
//! ```

pub(crate) mod types;

pub use types::{
    ActionDescription, ActionError, ActionList, ActionParameter, ActionResult, ActionSummary,
};

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::{ForceError, HttpError, Result};
use types::InvokeRequest;

/// Handler for Invocable Actions.
///
/// Obtain one from [`ForceClient::actions`](crate::client::ForceClient::actions).
#[derive(Debug)]
pub struct ActionsHandler<A: crate::auth::Authenticator> {
    inner: Arc<crate::session::Session<A>>,
}

impl<A: crate::auth::Authenticator> Clone for ActionsHandler<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// Checks one path segment: letters, digits, `_` and single `.` between
/// parts (`Account.Log_Call`), so a name cannot change the endpoint.
fn validate_segment(kind: &str, value: &str) -> Result<()> {
    let valid = !value.is_empty()
        && value.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
    if valid {
        Ok(())
    } else {
        Err(ForceError::InvalidInput(format!(
            "{kind} must be letters, digits, underscores and dots: {value:?}"
        )))
    }
}

impl<A: crate::auth::Authenticator> ActionsHandler<A> {
    #[must_use]
    pub(crate) const fn new(inner: Arc<crate::session::Session<A>>) -> Self {
        Self { inner }
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, error_msg: &str) -> Result<T> {
        let url = self.inner.resolve_url(path).await?;
        let request = self.inner.get(&url).build().map_err(HttpError::from)?;
        self.inner.send_request_and_decode(request, error_msg).await
    }

    async fn invoke<T: Serialize + Sync>(
        &self,
        path: &str,
        inputs: &[T],
    ) -> Result<Vec<ActionResult>> {
        if inputs.is_empty() {
            return Err(ForceError::InvalidInput(
                "an action invoke needs at least one input".to_owned(),
            ));
        }
        let url = self.inner.resolve_url(path).await?;
        let request = self
            .inner
            .post(&url)
            .json(&InvokeRequest { inputs })
            .build()
            .map_err(HttpError::from)?;
        self.inner
            .send_request_and_decode(request, "Invoke action failed")
            .await
    }

    /// Lists the standard actions (`GET actions/standard`).
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails.
    pub async fn list_standard(&self) -> Result<ActionList> {
        self.get("actions/standard", "List standard actions failed")
            .await
    }

    /// Lists the custom action types and their URLs (`GET actions/custom`),
    /// such as `flow` and `apex`.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails.
    pub async fn list_custom_types(&self) -> Result<BTreeMap<String, String>> {
        self.get("actions/custom", "List custom action types failed")
            .await
    }

    /// Lists the custom actions of one type (`GET actions/custom/{type}`).
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for an invalid type (no request
    /// is sent), or an error if the request fails.
    pub async fn list_custom(&self, action_type: &str) -> Result<ActionList> {
        validate_segment("action type", action_type)?;
        self.get(
            &format!("actions/custom/{action_type}"),
            "List custom actions failed",
        )
        .await
    }

    /// Describes a standard action (`GET actions/standard/{name}`).
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for an invalid name (no request
    /// is sent), or an error if the request fails.
    pub async fn describe_standard(&self, name: &str) -> Result<ActionDescription> {
        validate_segment("action name", name)?;
        self.get(
            &format!("actions/standard/{name}"),
            "Describe standard action failed",
        )
        .await
    }

    /// Describes a custom action (`GET actions/custom/{type}/{name}`).
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for an invalid type or name (no
    /// request is sent), or an error if the request fails.
    pub async fn describe_custom(
        &self,
        action_type: &str,
        name: &str,
    ) -> Result<ActionDescription> {
        validate_segment("action type", action_type)?;
        validate_segment("action name", name)?;
        self.get(
            &format!("actions/custom/{action_type}/{name}"),
            "Describe custom action failed",
        )
        .await
    }

    /// Invokes a standard action once per input (`POST actions/standard/{name}`).
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for an invalid name or no inputs
    /// (no request is sent), or an error if the request fails. A failed
    /// input is not an error: see its [`ActionResult`].
    pub async fn invoke_standard<T: Serialize + Sync>(
        &self,
        name: &str,
        inputs: &[T],
    ) -> Result<Vec<ActionResult>> {
        validate_segment("action name", name)?;
        self.invoke(&format!("actions/standard/{name}"), inputs)
            .await
    }

    /// Invokes a custom action once per input
    /// (`POST actions/custom/{type}/{name}`), such as `("flow", "My_Flow")`
    /// or `("apex", "MyInvocableClass")`.
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for an invalid type or name, or
    /// no inputs (no request is sent), or an error if the request fails. A
    /// failed input is not an error: see its [`ActionResult`].
    pub async fn invoke_custom<T: Serialize + Sync>(
        &self,
        action_type: &str,
        name: &str,
        inputs: &[T],
    ) -> Result<Vec<ActionResult>> {
        validate_segment("action type", action_type)?;
        validate_segment("action name", name)?;
        self.invoke(&format!("actions/custom/{action_type}/{name}"), inputs)
            .await
    }
}

#[cfg(all(test, feature = "mock"))]
mod tests {
    use super::*;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::Must;
    use serde_json::json;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const BASE: &str = "/services/data/v68.0/actions";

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
    async fn lists_and_describes_actions() {
        let (server, client) = setup().await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/standard")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"actions": [
                {"name": "chatterPost", "label": "Post to Chatter", "type": "CHATTERPOST",
                 "url": "/services/data/v68.0/actions/standard/chatterPost"}
            ]})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/custom")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "flow": "/services/data/v68.0/actions/custom/flow",
                "apex": "/services/data/v68.0/actions/custom/apex"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/custom/flow")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"actions": [
                {"name": "Welcome_Flow", "type": "FLOW"}
            ]})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/standard/chatterPost")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "name": "chatterPost", "type": "CHATTERPOST",
                "inputs": [{"name": "text", "type": "TEXTAREA", "required": true}],
                "outputs": [{"name": "feedItemId", "type": "REFERENCE"}]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/custom/quickAction/Account.Log_Call")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "name": "Account.Log_Call", "type": "QUICKACTION", "inputs": [], "outputs": []
            })))
            .mount(&server)
            .await;

        let actions = client.actions();
        let standard = actions.list_standard().await.must();
        assert_eq!(standard.actions[0].name, "chatterPost");
        assert_eq!(
            standard.actions[0].action_type.as_deref(),
            Some("CHATTERPOST")
        );
        let types = actions.list_custom_types().await.must();
        assert!(types.contains_key("flow") && types.contains_key("apex"));
        let flows = actions.list_custom("flow").await.must();
        assert_eq!(flows.actions[0].name, "Welcome_Flow");
        let chatter = actions.describe_standard("chatterPost").await.must();
        assert!(chatter.inputs[0].required);
        assert_eq!(chatter.outputs[0].name, "feedItemId");
        let quick = actions
            .describe_custom("quickAction", "Account.Log_Call")
            .await
            .must();
        assert_eq!(quick.name, "Account.Log_Call");
    }

    #[tokio::test]
    async fn invoke_sends_inputs_and_returns_one_result_per_input() {
        let (server, client) = setup().await;
        Mock::given(method("POST"))
            .and(path(format!("{BASE}/custom/flow/Welcome_Flow")))
            .and(body_json(
                json!({"inputs": [{"AccountId": "a"}, {"AccountId": "b"}]}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"actionName": "Welcome_Flow", "isSuccess": true, "errors": null,
                 "outputValues": {"Flow__InterviewStatus": "Finished"}},
                {"actionName": "Welcome_Flow", "isSuccess": false, "outputValues": null,
                 "errors": [{"statusCode": "INVALID_INPUT", "message": "bad id", "fields": []}]}
            ])))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("{BASE}/standard/chatterPost")))
            .and(body_json(
                json!({"inputs": [{"text": "hi", "subjectNameOrId": "me"}]}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"actionName": "chatterPost", "isSuccess": true, "errors": null,
                 "outputValues": {"feedItemId": "0D5000000000001AAA"}}
            ])))
            .expect(1)
            .mount(&server)
            .await;

        let results = client
            .actions()
            .invoke_custom(
                "flow",
                "Welcome_Flow",
                &[json!({"AccountId": "a"}), json!({"AccountId": "b"})],
            )
            .await
            .must();
        assert_eq!(results.len(), 2);
        assert!(results[0].is_success);
        assert!(!results[1].is_success);
        assert_eq!(
            results[1].errors[0].status_code.as_deref(),
            Some("INVALID_INPUT")
        );

        let posted = client
            .actions()
            .invoke_standard(
                "chatterPost",
                &[json!({"text": "hi", "subjectNameOrId": "me"})],
            )
            .await
            .must();
        assert_eq!(
            posted[0].output_values,
            Some(json!({"feedItemId": "0D5000000000001AAA"}))
        );
    }

    #[tokio::test]
    async fn invalid_names_and_empty_inputs_send_no_request() {
        let (server, client) = setup().await;
        let actions = client.actions();
        let inputs = [json!({})];
        for bad in ["", "a/b", "..", "a..b", ".a", "a?b", "a b"] {
            assert!(matches!(
                actions.invoke_standard(bad, &inputs).await,
                Err(ForceError::InvalidInput(_))
            ));
            assert!(matches!(
                actions.list_custom(bad).await,
                Err(ForceError::InvalidInput(_))
            ));
            assert!(matches!(
                actions.describe_custom("flow", bad).await,
                Err(ForceError::InvalidInput(_))
            ));
        }
        assert!(matches!(
            actions.describe_standard("a/b").await,
            Err(ForceError::InvalidInput(_))
        ));
        let none: [serde_json::Value; 0] = [];
        assert!(matches!(
            actions.invoke_custom("flow", "Welcome_Flow", &none).await,
            Err(ForceError::InvalidInput(_))
        ));
        assert!(
            server
                .received_requests()
                .await
                .unwrap_or_default()
                .is_empty()
        );
        assert!(format!("{:?}", actions.clone()).contains("ActionsHandler"));
    }

    #[tokio::test]
    async fn http_errors_are_mapped() {
        let (server, client) = setup().await;
        Mock::given(method("POST"))
            .and(path(format!("{BASE}/custom/apex/Missing")))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!([
                {"errorCode": "NOT_FOUND", "message": "no such action"}
            ])))
            .mount(&server)
            .await;
        assert!(
            client
                .actions()
                .invoke_custom("apex", "Missing", &[json!({})])
                .await
                .is_err()
        );
    }
}
