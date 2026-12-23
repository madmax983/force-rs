//! Salesforce GraphQL API handler.
//!
//! The GraphQL API (`POST /services/data/vXX.0/graphql`) provides a unified
//! query interface using the GraphQL query language. Unlike the REST API,
//! GraphQL allows requesting specific fields, nested relationships, and
//! multiple objects in a single request.
//!
//! # Feature Flag
//!
//! This module requires the `graphql` feature flag:
//! ```toml
//! [dependencies]
//! force = { version = "...", features = ["graphql"] }
//! ```
//!
//! # Usage
//!
//! ```no_run
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! # use force::client::builder;
//! # let auth = force::auth::ClientCredentials::new_production("client-id", "client-secret");
//! use force::api::graphql::GraphqlRequest;
//!
//! let client = builder().authenticate(auth).build().await?;
//! let gql = client.graphql();
//!
//! // Simple raw query
//! let data = gql.query_raw("{ uiapi { query { Account { edges { node { Id } } } } } }", None).await?;
//!
//! // Typed query with variables
//! let req = GraphqlRequest::new("query($limit: Int) { ... }")
//!     .with_variables(serde_json::json!({"limit": 10}));
//! # #[derive(serde::Deserialize)] struct MyData {}
//! let result: MyData = gql.query(&req).await?;
//!
//! // Labels in French, sent as a GET request
//! let labels = client
//!     .graphql()
//!     .with_language("fr")
//!     .via_get()
//!     .query_raw(r#"{ uiapi { objectInfos(apiNames: ["Account"]) { label } } }"#, None)
//!     .await?;
//! # Ok(())
//! # }
//! ```

pub(crate) mod error;
pub(crate) mod lookup;
pub(crate) mod types;

// Re-export key types at module level
pub use error::GraphqlErrorResponse;
pub use lookup::{
    LookupEdge, LookupRecord, LookupRecords, LookupSearchType, LookupValues, LookupValuesRequest,
};
pub use types::{GraphqlError, GraphqlErrorLocation, GraphqlRequest, GraphqlResponse};

use crate::error::{ForceError, HttpError, Result, SerializationError};
use reqwest::header::ACCEPT_LANGUAGE;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::Arc;

/// GraphQL API handler for Salesforce.
///
/// Provides access to the Salesforce GraphQL API via a single endpoint.
/// The handler supports typed queries, raw queries, and partial-success inspection.
///
/// Requests are POSTs in the calling user's language. [`with_language`](Self::with_language)
/// and [`via_get`](Self::via_get) change that for every query made through the
/// returned handler.
///
/// Obtain a handler from [`ForceClient::graphql`](crate::client::ForceClient::graphql).
#[derive(Debug)]
pub struct GraphqlHandler<A: crate::auth::Authenticator> {
    /// Reference to the shared session state.
    inner: Arc<crate::session::Session<A>>,
    /// `Accept-Language` value, if set.
    language: Option<String>,
    /// Sends queries with GET instead of POST.
    use_get: bool,
}

impl<A: crate::auth::Authenticator> Clone for GraphqlHandler<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            language: self.language.clone(),
            use_get: self.use_get,
        }
    }
}

impl<A: crate::auth::Authenticator> GraphqlHandler<A> {
    /// Creates a new GraphQL handler wrapping the given session.
    #[must_use]
    pub(crate) fn new(inner: Arc<crate::session::Session<A>>) -> Self {
        Self {
            inner,
            language: None,
            use_get: false,
        }
    }

    /// Returns labels in `language`, sent as the `Accept-Language` header.
    ///
    /// Takes a single locale such as `"fr"` or `"zh_CN"`, not a weighted list.
    /// Any other value makes each query fail with
    /// [`ForceError::InvalidInput`] before a request is sent.
    ///
    /// A `locale` argument in the query wins over this header. Without either,
    /// Salesforce uses the calling user's language. The header applies to
    /// `objectInfos`, `platform.labels` and `platform.i18n` from v68.0, and to
    /// `recordLayouts` from v69.0.
    #[must_use]
    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    /// Sends queries as GET requests, with the request object in the URL.
    ///
    /// For read-only queries: Salesforce does not support mutations over GET.
    /// Documented in the v69.0 (Spring '27) release notes; older API versions
    /// may reject it.
    ///
    /// GET requests get the client's read retry policy, which retries more
    /// failures than the POST one. The query and its variables become part of
    /// the URL, so they can show up in proxy and server logs, and a long query
    /// can exceed the server's URL length limit. Use POST for those.
    #[must_use]
    pub const fn via_get(mut self) -> Self {
        self.use_get = true;
        self
    }

    /// Resolves the GraphQL endpoint URL.
    ///
    /// Returns: `{instance_url}/services/data/{version}/graphql`
    pub(crate) async fn resolve_graphql_url(&self) -> Result<String> {
        self.inner.resolve_url("graphql").await
    }

    /// Executes a GraphQL request and returns the deserialized `data` field.
    ///
    /// If the response contains errors without data, returns
    /// [`ForceError::GraphQL`](crate::error::ForceError::GraphQL).
    /// If both `data` and `errors` are present (partial success), the data is
    /// returned — use [`query_with_errors`](Self::query_with_errors) to inspect
    /// errors in that case.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The HTTP request fails (network, auth, rate limit)
    /// - The response contains GraphQL errors without data
    /// - The response body cannot be deserialized
    pub async fn query<T: DeserializeOwned>(&self, request: &GraphqlRequest) -> Result<T> {
        let envelope: GraphqlResponse<T> = self.query_with_errors(request).await?;

        match (envelope.data, envelope.errors) {
            (Some(data), _) => Ok(data),
            (None, Some(errors)) if !errors.is_empty() => Err(GraphqlErrorResponse(errors).into()),
            (None, _) => Err(ForceError::InvalidInput(
                "GraphQL response contained neither data nor errors".to_string(),
            )),
        }
    }

    /// Executes a GraphQL request and returns the full response envelope.
    ///
    /// Use this when you need to inspect both `data` and `errors` (partial
    /// success), or when you want access to response extensions.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP request fails or the response cannot be deserialized.
    pub async fn query_with_errors<T: DeserializeOwned>(
        &self,
        request: &GraphqlRequest,
    ) -> Result<GraphqlResponse<T>> {
        let http_request = self.build_request(request).await?;
        let response = self
            .inner
            .execute_and_check_success(http_request, "GraphQL request failed")
            .await?;

        let bytes = crate::http::error::read_capped_body_bytes(response, 100 * 1024 * 1024).await?;
        serde_json::from_slice::<GraphqlResponse<T>>(&bytes)
            .map_err(SerializationError::from)
            .map_err(Into::into)
    }

    /// Builds the HTTP request with this handler's method and language.
    async fn build_request(&self, request: &GraphqlRequest) -> Result<reqwest::Request> {
        if let Some(language) = &self.language
            && !is_single_locale(language)
        {
            return Err(ForceError::InvalidInput(format!(
                "GraphQL language must be a single locale such as \"fr\" or \"zh_CN\", got {language:?}"
            )));
        }

        let url = self.resolve_graphql_url().await?;
        let mut builder = if self.use_get {
            let query_input = serde_json::to_string(request).map_err(SerializationError::from)?;
            self.inner.get(&url).query(&[("queryInput", query_input)])
        } else {
            self.inner.post(&url).json(request)
        };
        if let Some(language) = &self.language {
            builder = builder.header(ACCEPT_LANGUAGE, language);
        }
        Ok(builder.build().map_err(HttpError::from)?)
    }

    /// Convenience method: executes a raw GraphQL query string.
    ///
    /// Returns the inner `data` field as `serde_json::Value`.
    ///
    /// Unlike [`query`](Self::query), which returns `data` on partial success,
    /// `query_raw` treats any non-empty `errors` array as a failure and returns
    /// [`ForceError::GraphQL`](crate::error::ForceError::GraphQL). This prevents
    /// silently handing back a `data` document whose requested fields are `null`
    /// because the server reported errors alongside it. Use
    /// [`query_with_errors`](Self::query_with_errors) when you need to inspect
    /// partial-success data and errors together.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails, the response contains a non-empty
    /// `errors` array, or the response contains neither data nor errors.
    pub async fn query_raw(&self, query: &str, variables: Option<Value>) -> Result<Value> {
        let mut request = GraphqlRequest::new(query);
        if let Some(vars) = variables {
            request = request.with_variables(vars);
        }

        let envelope: GraphqlResponse<Value> = self.query_with_errors(&request).await?;

        match (envelope.data, envelope.errors) {
            (_, Some(errors)) if !errors.is_empty() => Err(GraphqlErrorResponse(errors).into()),
            (Some(data), _) => Ok(data),
            (None, _) => Err(ForceError::InvalidInput(
                "GraphQL response contained neither data nor errors".to_string(),
            )),
        }
    }
}

/// Returns true for one locale code: ASCII letters and digits in parts joined
/// by `_` or `-`.
fn is_single_locale(language: &str) -> bool {
    language
        .split(['_', '-'])
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()))
}

#[cfg(test)]
mod tests {
    use crate::client::{ForceClient, builder};
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::{Must, MustMsg};

    async fn test_client() -> ForceClient<MockAuthenticator> {
        let auth = MockAuthenticator::new("test_token", "https://test.salesforce.com");
        builder()
            .authenticate(auth)
            .build()
            .await
            .must_msg("failed to create test client")
    }

    #[tokio::test]
    async fn test_graphql_handler_construction() {
        let client = test_client().await;
        let _handler = client.graphql();
    }

    #[tokio::test]
    async fn test_graphql_handler_is_cloneable() {
        let client = test_client().await;
        let h1 = client.graphql();
        let h2 = h1.clone();
        let url1 = h1.resolve_graphql_url().await.must();
        let url2 = h2.resolve_graphql_url().await.must();
        assert_eq!(url1, url2);
    }

    #[tokio::test]
    async fn test_resolve_graphql_url() {
        let client = test_client().await;
        let handler = client.graphql();
        let url = handler.resolve_graphql_url().await.must();
        assert!(url.contains("/services/data/"));
        assert!(url.ends_with("/graphql"));
    }

    #[tokio::test]
    async fn test_graphql_url_includes_api_version() {
        let client = test_client().await;
        let handler = client.graphql();
        let url = handler.resolve_graphql_url().await.must();
        assert!(url.contains("v68.0"), "URL should contain API version");
    }

    #[tokio::test]
    async fn test_graphql_handler_debug() {
        let client = test_client().await;
        let handler = client.graphql();
        let debug = format!("{handler:?}");
        assert_ne!(debug.len(), 0);
    }

    #[tokio::test]
    async fn test_multiple_handlers_share_session() {
        let client = test_client().await;
        let h1 = client.graphql();
        let h2 = client.graphql();
        let url1 = h1.resolve_graphql_url().await.must();
        let url2 = h2.resolve_graphql_url().await.must();
        assert_eq!(url1, url2);
    }
}

#[cfg(test)]
mod integration_tests {
    #![allow(clippy::items_after_statements)]

    use super::*;
    use crate::client::builder;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::Must;
    use serde::Deserialize;
    use serde_json::json;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn setup() -> (MockServer, GraphqlHandler<MockAuthenticator>) {
        let mock_server = MockServer::start().await;
        let auth = MockAuthenticator::new("test_token", &mock_server.uri());
        let client = builder().authenticate(auth).build().await.must();
        let handler = client.graphql();
        (mock_server, handler)
    }

    #[tokio::test]
    async fn test_query_success() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .and(header("Authorization", "Bearer test_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "uiapi": {
                        "query": {
                            "Account": {
                                "edges": [
                                    {"node": {"Id": "001xx000003DHP0AAA", "Name": {"value": "Acme"}}}
                                ]
                            }
                        }
                    }
                }
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new(
            "{ uiapi { query { Account { edges { node { Id Name { value } } } } } } }",
        );
        let data: Value = handler.query(&req).await.must();
        assert_eq!(
            data["uiapi"]["query"]["Account"]["edges"][0]["node"]["Id"],
            "001xx000003DHP0AAA"
        );
    }

    #[tokio::test]
    async fn test_query_with_variables() {
        let (mock_server, handler) = setup().await;

        let expected_body = json!({
            "query": "query($limit: Int) { uiapi { query { Account(first: $limit) { edges { node { Id } } } } } }",
            "variables": {"limit": 5}
        });

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .and(body_json(&expected_body))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"uiapi": {"query": {"Account": {"edges": []}}}}
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new(
            "query($limit: Int) { uiapi { query { Account(first: $limit) { edges { node { Id } } } } } }",
        )
        .with_variables(json!({"limit": 5}));

        let data: Value = handler.query(&req).await.must();
        assert_eq!(
            data["uiapi"]["query"]["Account"]["edges"]
                .as_array()
                .must()
                .len(),
            0
        );
    }

    #[tokio::test]
    async fn test_query_with_operation_name() {
        let (mock_server, handler) = setup().await;

        let expected_body = json!({
            "query": "query GetAccounts { uiapi { query { Account { edges { node { Id } } } } } }",
            "operationName": "GetAccounts"
        });

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .and(body_json(&expected_body))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"result": "ok"}
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new(
            "query GetAccounts { uiapi { query { Account { edges { node { Id } } } } } }",
        )
        .with_operation_name("GetAccounts");

        let _: Value = handler.query(&req).await.must();
    }

    #[tokio::test]
    async fn test_query_errors_empty() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": null,
                "errors": []
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new("{ bad query }");
        let result: crate::error::Result<Value> = handler.query(&req).await;

        let Err(err) = result else {
            panic!("Expected an error");
        };
        let err_msg = err.to_string();
        assert!(
            err_msg.contains("neither data nor errors"),
            "Error should complain about neither data nor errors, got: {err_msg}"
        );
    }

    #[tokio::test]
    async fn test_query_graphql_errors_only() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": null,
                "errors": [
                    {
                        "message": "Cannot query field 'Foo' on type 'Account'",
                        "locations": [{"line": 1, "column": 45}],
                        "extensions": {"errorCode": "INVALID_FIELD"}
                    }
                ]
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new("{ bad query }");
        let result: crate::error::Result<Value> = handler.query(&req).await;

        let Err(err) = result else {
            panic!("Expected an error");
        };
        let err_msg = err.to_string();
        assert!(
            err_msg.contains("Cannot query field 'Foo'"),
            "Error should contain the GraphQL error message, got: {err_msg}"
        );
    }

    #[tokio::test]
    async fn test_query_partial_success_returns_data() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"partial": "result"},
                "errors": [{"message": "Insufficient access to field 'Revenue'"}]
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new("{ partial query }");
        // query<T> returns data when both data and errors present
        let data: Value = handler.query(&req).await.must();
        assert_eq!(data["partial"], "result");
    }

    #[tokio::test]
    async fn test_query_with_errors_returns_envelope() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"partial": "result"},
                "errors": [{"message": "Warning: deprecated field"}]
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new("{ query }");
        let envelope: GraphqlResponse<Value> = handler.query_with_errors(&req).await.must();

        assert!(envelope.data.is_some());
        assert!(envelope.has_errors());
        assert_eq!(
            envelope.errors.must()[0].message,
            "Warning: deprecated field"
        );
    }

    #[tokio::test]
    async fn test_query_http_error() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(500).set_body_string("Internal Server Error"))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new("{ query }");
        let result: crate::error::Result<Value> = handler.query(&req).await;
        let Err(err) = result else {
            panic!("Expected an error");
        };
        assert!(
            matches!(
                err,
                crate::error::ForceError::Api(_) | crate::error::ForceError::Http(_)
            ),
            "Expected Api or Http error, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_query_raw_convenience() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"count": 42}
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let data = handler.query_raw("{ count }", None).await.must();
        assert_eq!(data["count"], 42);
    }

    #[tokio::test]
    async fn test_query_raw_returns_inner_data_uiapi_shape() {
        let (mock_server, handler) = setup().await;

        // Real-shaped Salesforce UI API GraphQL success envelope. `Id` is a plain
        // `ID!` scalar leaf, so it is returned as a bare string (queried as
        // `node { Id }`), unlike regular fields which are `{ value }` objects.
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "uiapi": {
                        "query": {
                            "Account": {
                                "edges": [
                                    {"node": {"Id": "001xx000003DHP0AAA"}}
                                ]
                            }
                        }
                    }
                }
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let data = handler
            .query_raw(
                "{ uiapi { query { Account(first: 1) { edges { node { Id } } } } } }",
                None,
            )
            .await
            .must();

        // query_raw returns the INNER data object, so `uiapi` is directly addressable.
        let account = &data["uiapi"]["query"]["Account"];
        assert!(
            account.is_object(),
            "expected Account object, got {account:?}"
        );
        assert!(account["edges"].is_array());
        assert_eq!(
            account["edges"][0]["node"]["Id"], "001xx000003DHP0AAA",
            "Id is a scalar leaf, returned as a bare string"
        );
    }

    #[tokio::test]
    async fn test_query_raw_surfaces_graphql_errors() {
        let (mock_server, handler) = setup().await;

        // data:null with a non-empty errors array must become Err, not a null value.
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": null,
                "errors": [
                    {
                        "message": "Cannot query field 'Bogus' on type 'Account'",
                        "extensions": {"errorCode": "INVALID_FIELD"}
                    }
                ]
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let result = handler.query_raw("{ bad }", None).await;
        let Err(err) = result else {
            panic!("Expected an error when the envelope carries GraphQL errors");
        };
        assert!(
            err.to_string().contains("Cannot query field 'Bogus'"),
            "Error should contain the GraphQL error message, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_query_raw_surfaces_errors_even_with_partial_data() {
        let (mock_server, handler) = setup().await;

        // Partial success: data present but a non-empty errors array. query_raw
        // must fail rather than silently returning a document with null fields.
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"uiapi": {"query": {"Account": null}}},
                "errors": [{"message": "Insufficient access to Account"}]
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let result = handler.query_raw("{ partial }", None).await;
        let Err(err) = result else {
            panic!("Expected an error for partial-success with errors");
        };
        assert!(err.to_string().contains("Insufficient access to Account"));
    }

    #[tokio::test]
    async fn test_query_raw_with_variables() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"result": "ok"}
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let data = handler
            .query_raw("query($x: Int) { f(x: $x) }", Some(json!({"x": 1})))
            .await
            .must();
        assert_eq!(data["result"], "ok");
    }

    #[tokio::test]
    async fn test_query_typed_deserialization() {
        let (mock_server, handler) = setup().await;

        #[derive(Debug, Deserialize)]
        struct AccountData {
            name: String,
            count: u32,
        }

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"name": "Acme", "count": 7}
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new("{ query }");
        let data: AccountData = handler.query(&req).await.must();
        assert_eq!(data.name, "Acme");
        assert_eq!(data.count, 7);
    }

    #[tokio::test]
    async fn test_query_empty_response() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new("{ query }");
        let result: crate::error::Result<Value> = handler.query(&req).await;
        let Err(err_val) = result else {
            panic!("Expected an error");
        };
        let err = err_val.to_string();
        assert!(err.contains("neither data nor errors"), "Got: {err}");
    }

    #[tokio::test]
    async fn test_query_salesforce_realistic_response() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "uiapi": {
                        "query": {
                            "Account": {
                                "edges": [
                                    {
                                        "node": {
                                            "Id": "001xx000003DHP0AAA",
                                            "Name": {"value": "Acme Corp", "displayValue": null},
                                            "Industry": {"value": "Technology", "displayValue": "Technology"}
                                        },
                                        "cursor": "eyJsaW1pdCI6MSwib2Zmc2V0IjowfQ=="
                                    }
                                ],
                                "pageInfo": {
                                    "hasNextPage": true,
                                    "hasPreviousPage": false
                                },
                                "totalCount": 150
                            }
                        }
                    }
                }
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new(
            "{ uiapi { query { Account(first: 1) { edges { node { Id Name { value } Industry { value displayValue } } cursor } pageInfo { hasNextPage } totalCount } } } }",
        );
        let data: Value = handler.query(&req).await.must();

        let account = &data["uiapi"]["query"]["Account"];
        assert_eq!(account["totalCount"], 150);
        assert_eq!(account["pageInfo"]["hasNextPage"], true);

        let node = &account["edges"][0]["node"];
        assert_eq!(node["Name"]["value"], "Acme Corp");
        assert_eq!(node["Industry"]["displayValue"], "Technology");
    }

    #[tokio::test]
    async fn test_with_language_sends_accept_language_on_every_query_method() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/graphql"))
            .and(header("Accept-Language", "zh_CN"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"uiapi": {"lookupValues": []}}
            })))
            .expect(4)
            .mount(&mock_server)
            .await;

        let handler = handler.with_language("zh_CN");
        let req = GraphqlRequest::new("{ uiapi }");
        let _: Value = handler.query(&req).await.must();
        let _: GraphqlResponse = handler.query_with_errors(&req).await.must();
        handler.query_raw("{ uiapi }", None).await.must();
        handler
            .lookup_values(&LookupValuesRequest::new("Opportunity", "AccountId"))
            .await
            .must();
    }

    #[tokio::test]
    async fn test_default_handler_posts_without_accept_language() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {}})))
            .expect(1)
            .mount(&mock_server)
            .await;

        // Configuring a clone must not change the original handler.
        let _configured = handler.clone().with_language("fr").via_get();
        handler.query_raw("{ uiapi }", None).await.must();

        let sent = mock_server.received_requests().await.must();
        assert!(!sent[0].headers.contains_key("accept-language"));
        assert_eq!(sent[0].url.query(), None);
    }

    #[tokio::test]
    async fn test_with_language_rejects_anything_but_one_locale() {
        let (mock_server, handler) = setup().await;

        for language in ["", " ", "fr, en;q=0.8", "*", "fr\r\nX-Evil: 1", "fr CA"] {
            let result = handler
                .clone()
                .with_language(language)
                .query_raw("{ uiapi }", None)
                .await;
            assert!(
                matches!(result, Err(crate::error::ForceError::InvalidInput(_))),
                "{language:?} should be rejected, got {result:?}"
            );
        }
        assert_eq!(mock_server.received_requests().await.must().len(), 0);
    }

    #[tokio::test]
    async fn test_via_get_sends_the_request_object_as_query_input() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/graphql"))
            .and(header("Authorization", "Bearer test_token"))
            .and(header("Accept-Language", "fr"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"result": "ok"}
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let req = GraphqlRequest::new(
            "query byName($name: String) { uiapi { query { Account(where: { Name: { eq: $name } }) { totalCount } } } }",
        )
        .with_variables(json!({"name": "A&B + C=D #1 100% é"}))
        .with_operation_name("byName");
        let data: Value = handler
            .with_language("fr")
            .via_get()
            .query(&req)
            .await
            .must();
        assert_eq!(data["result"], "ok");

        let sent = mock_server.received_requests().await.must();
        assert_eq!(sent[0].body, [] as [u8; 0]);
        assert!(!sent[0].headers.contains_key("content-type"));
        let pairs: Vec<_> = sent[0].url.query_pairs().into_owned().collect();
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, "queryInput");
        let input: Value = serde_json::from_str(&pairs[0].1).must();
        assert_eq!(input, serde_json::to_value(&req).must());
    }

    #[tokio::test]
    async fn test_via_get_surfaces_graphql_errors() {
        let (mock_server, handler) = setup().await;

        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": null,
                "errors": [{"message": "Mutations aren't supported in GET requests"}]
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let result = handler
            .via_get()
            .query_raw("mutation { uiapi }", None)
            .await;
        assert!(matches!(result, Err(crate::error::ForceError::GraphQL(_))));
    }
}
