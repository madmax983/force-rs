//! Salesforce Data Cloud REST Connect API handler.
//!
//! The Data Cloud API (`/services/data/vXX.0/ssot/`) provides access to the
//! Salesforce Data Cloud (formerly CDP) platform, including SQL queries,
//! calculated insights, and data ingestion.
//!
//! SQL runs through the Query Connect API (`ssot/query-sql`):
//! [`execute_sql`](DataCloudHandler::execute_sql) submits, waits and pages in
//! one call, and [`submit_sql_query`](DataCloudHandler::submit_sql_query),
//! [`sql_query_status`](DataCloudHandler::sql_query_status),
//! [`sql_query_rows`](DataCloudHandler::sql_query_rows) and
//! [`cancel_sql_query`](DataCloudHandler::cancel_sql_query) expose each step.
//! The legacy `ssot/query` endpoint is still reachable through the deprecated
//! `query_sql`.
//!
//! Data Cloud uses a separate tenant endpoint and requires a two-step token
//! exchange. The [`DataCloudHandler`] manages this transparently via the
//! [`DataCloudAuthenticator`] decorator.
//!
//! # Feature Flag
//!
//! This module requires the `data_cloud` feature flag:
//! ```toml
//! [dependencies]
//! force = { version = "...", features = ["data_cloud"] }
//! ```
//!
//! # Usage
//!
//! ```no_run
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! # use force::client::builder;
//! # let auth = force::auth::ClientCredentials::new_production("client-id", "client-secret");
//! use force::auth::DataCloudConfig;
//!
//! let client = builder()
//!     .authenticate(auth)
//!     .with_data_cloud(DataCloudConfig::default())
//!     .build()
//!     .await?;
//!
//! let dc = client.data_cloud()?;
//! let result = dc.execute_sql("SELECT * FROM UnifiedProfile__dlm LIMIT 10").await?;
//! # Ok(())
//! # }
//! ```

pub(crate) mod query;
pub(crate) mod query_connect;
pub(crate) mod sql;
pub(crate) mod types;

pub use query::SqlQueryResponse;
pub use query_connect::{
    CompletionStatus, QuerySqlOptions, QuerySqlRequest, QuerySqlResponse, SqlParameter,
    SqlQueryPolicy, SqlQueryResult, SqlQueryRows, SqlQueryStatus,
};
pub use types::{ColumnMetadata, DataCloudRecord, SqlQueryRequest};

use crate::auth::data_cloud::DataCloudAuthenticator;
use crate::error::Result;
use std::sync::Arc;

/// Data Cloud API handler.
///
/// Provides access to the Salesforce Data Cloud REST Connect API endpoints.
/// Internally wraps a [`Session`](crate::session::Session) authenticated with
/// a [`DataCloudAuthenticator`], which manages the token exchange transparently.
///
/// Obtain a handler from [`ForceClient::data_cloud`](crate::client::ForceClient::data_cloud).
#[derive(Debug)]
pub struct DataCloudHandler<A: crate::auth::Authenticator> {
    /// Reference to the Data Cloud session state.
    inner: Arc<crate::session::Session<DataCloudAuthenticator<A>>>,
}

impl<A: crate::auth::Authenticator> Clone for DataCloudHandler<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<A: crate::auth::Authenticator> DataCloudHandler<A> {
    /// Creates a new Data Cloud handler wrapping the given session.
    #[must_use]
    pub(crate) fn new(inner: Arc<crate::session::Session<DataCloudAuthenticator<A>>>) -> Self {
        Self { inner }
    }

    /// Resolves a Data Cloud API path to a full URL.
    ///
    /// Constructs: `{dc_instance_url}/services/data/{version}/ssot/{path}`
    pub(crate) async fn resolve_dc_url(&self, path: &str) -> Result<String> {
        let clean = path.trim_start_matches('/');
        if clean.is_empty() {
            self.inner.resolve_url("ssot").await
        } else {
            self.inner.resolve_url(&format!("ssot/{clean}")).await
        }
    }

    /// Helper: POST to a Data Cloud path and deserialize the JSON response.
    pub(crate) async fn post<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &(impl serde::Serialize + Sync),
        error_msg: &str,
    ) -> Result<T> {
        let url = self.resolve_dc_url(path).await?;
        let request = self
            .inner
            .post(&url)
            .json(body)
            .build()
            .map_err(crate::error::HttpError::from)?;
        self.inner.send_request_and_decode(request, error_msg).await
    }

    /// Helper: GET a Data Cloud path and deserialize the JSON response.
    pub(crate) async fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: Option<&[(&str, &str)]>,
        error_msg: &str,
    ) -> Result<T> {
        let url = self.resolve_dc_url(path).await?;
        let mut req = self.inner.get(&url);
        if let Some(params) = query {
            req = req.query(params);
        }
        let request = req.build().map_err(crate::error::HttpError::from)?;
        self.inner.send_request_and_decode(request, error_msg).await
    }
}

#[cfg(test)]
mod tests {

    use crate::auth::DataCloudConfig;
    use crate::client::{ForceClient, builder};
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::{Must, MustMsg};

    async fn test_dc_client() -> ForceClient<MockAuthenticator> {
        let auth = MockAuthenticator::new("test_token", "https://test.salesforce.com");
        builder()
            .authenticate(auth)
            .with_data_cloud(DataCloudConfig::default())
            .build()
            .await
            .must_msg("failed to create test client with DC")
    }

    async fn test_client_no_dc() -> ForceClient<MockAuthenticator> {
        let auth = MockAuthenticator::new("test_token", "https://test.salesforce.com");
        builder()
            .authenticate(auth)
            .build()
            .await
            .must_msg("failed to create test client without DC")
    }

    #[tokio::test]
    async fn test_data_cloud_handler_construction() {
        let client = test_dc_client().await;
        let _handler = client.data_cloud().must();
    }

    fn assert_clone<T: Clone>() {}

    #[tokio::test]
    async fn test_data_cloud_handler_is_cloneable() {
        assert_clone::<super::DataCloudHandler<MockAuthenticator>>();
    }

    #[tokio::test]
    async fn test_data_cloud_not_configured_returns_error() {
        let client = test_client_no_dc().await;
        let result = client.data_cloud();
        assert!(result.is_err());
        let Err(err) = result else {
            panic!("Expected error")
        };
        let err = err.to_string();
        assert!(
            err.contains("Data Cloud not configured"),
            "Error should mention DC not configured, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_data_cloud_handler_debug() {
        let client = test_dc_client().await;
        let handler = client.data_cloud().must();
        let debug = format!("{handler:?}");
        assert_ne!(debug.len(), 0);
    }

    #[tokio::test]
    async fn test_client_clone_preserves_dc_session() {
        let client = test_dc_client().await;
        let cloned = client.clone(); // Intentional: verifies Clone preserves DC session
        std::hint::black_box(client);
        assert!(cloned.data_cloud().is_ok());
    }

    #[tokio::test]
    async fn test_builder_without_dc_still_works() {
        let client = test_client_no_dc().await;
        // Platform APIs should still work
        assert_eq!(
            client.config().api_version,
            crate::types::ApiVersion::V68.into()
        );
    }

    #[tokio::test]
    async fn test_builder_with_dc_api_version_override() {
        let auth = MockAuthenticator::new("test_token", "https://test.salesforce.com");
        let client = builder()
            .authenticate(auth)
            .with_data_cloud(DataCloudConfig {
                api_version: Some(crate::types::ApiVersion::V64.into()),
                ..Default::default()
            })
            .build()
            .await
            .must();

        // Platform API version unchanged
        assert_eq!(
            client.config().api_version,
            crate::types::ApiVersion::V68.into()
        );
        // DC handler exists
        assert!(client.data_cloud().is_ok());
    }
}
