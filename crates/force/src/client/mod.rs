//! Salesforce API client.
//!
//! This module provides the core `ForceClient` and builder types.

mod builder;

pub use builder::{AuthenticatedBuilder, ForceClientBuilder, HasAuth, NoAuth};

use crate::config::ClientConfig;
use crate::session::Session;
use std::sync::Arc;

/// Salesforce API client.
///
/// The client handles authentication and provides access to API handlers.
/// Clients are cheaply cloneable via `Arc`.
#[derive(Debug)]
pub struct ForceClient<A: crate::auth::authenticator::Authenticator> {
    inner: Arc<Session<A>>,
    /// Optional Data Cloud session (created when `.with_data_cloud()` is called on the builder).
    #[cfg(feature = "data_cloud")]
    dc_session: Option<Arc<Session<crate::auth::DataCloudAuthenticator<A>>>>,
}

impl<A: crate::auth::authenticator::Authenticator> Clone for ForceClient<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            #[cfg(feature = "data_cloud")]
            dc_session: self.dc_session.clone(),
        }
    }
}

/// Public builder constructor (not tied to a specific authenticator).
#[must_use]
pub fn builder() -> ForceClientBuilder<NoAuth> {
    ForceClientBuilder::new()
}

/// Generates a handler accessor method on `ForceClient`.
///
/// Each handler is a lightweight wrapper around `Arc<Session<A>>`.
/// This macro eliminates copy-paste while preserving per-method doc
/// comments and feature gates.
macro_rules! handler_accessor {
    (
        $(#[$meta:meta])*
        pub fn $name:ident -> $Handler:ty
    ) => {
        $(#[$meta])*
        #[must_use]
        pub fn $name(&self) -> $Handler {
            <$Handler>::new(Arc::clone(&self.inner))
        }
    };
}

impl<A: crate::auth::authenticator::Authenticator> ForceClient<A> {
    /// A client on a session that another client shares, for example the one in
    /// `force-pubsub`. It has no Data Cloud session.
    #[must_use]
    pub const fn from_session(session: Arc<Session<A>>) -> Self {
        Self {
            inner: session,
            #[cfg(feature = "data_cloud")]
            dc_session: None,
        }
    }

    /// Returns the client configuration.
    #[must_use]
    pub fn config(&self) -> &ClientConfig {
        &self.inner.config
    }

    /// Returns the current access token, refreshing if necessary.
    ///
    /// # Errors
    ///
    /// Returns an error if authentication or token refresh fails.
    pub async fn token(&self) -> crate::error::Result<crate::auth::token::AccessToken> {
        self.inner.token_manager.token().await
    }

    /// Returns the shared session state.
    ///
    /// Used by API handlers internally and by extension crates like `force-pubsub`
    /// to access the same authentication and HTTP state without duplicating auth logic.
    #[must_use]
    pub fn session(&self) -> Arc<Session<A>> {
        Arc::clone(&self.inner)
    }

    handler_accessor! {
        /// Creates a REST API handler for this client.
        ///
        /// Provides CRUD operations, queries, search, describe, and limits.
        #[cfg(feature = "rest")]
        pub fn rest -> crate::api::rest::RestHandler<A>
    }

    handler_accessor! {
        /// Creates a Files API handler for this client.
        ///
        /// Provides upload/download of `ContentVersion` binaries and linking
        /// documents to records via `ContentDocumentLink`.
        #[cfg(feature = "files")]
        pub fn files -> crate::api::files::FilesHandler<A>
    }

    handler_accessor! {
        /// Creates a Bulk API 2.0 handler for this client.
        ///
        /// Provides high-volume data operations and bulk queries.
        #[cfg(feature = "bulk")]
        pub fn bulk -> crate::api::bulk::BulkHandler<A>
    }

    handler_accessor! {
        /// Creates a Tooling API handler for this client.
        ///
        /// Provides CRUD, queries, and metadata for development objects.
        #[cfg(feature = "tooling")]
        pub fn tooling -> crate::api::tooling::ToolingHandler<A>
    }

    handler_accessor! {
        /// Creates a Composite API handler for this client.
        ///
        /// Provides batch and graph operations.
        #[cfg(feature = "composite")]
        pub fn composite -> crate::api::composite::CompositeHandler<A>
    }

    handler_accessor! {
        /// Creates a UI API handler for this client.
        ///
        /// Provides layout-aware records, object metadata, list views,
        /// actions, lookups, and favorites.
        #[cfg(feature = "ui")]
        pub fn ui -> crate::api::ui::UiHandler<A>
    }

    handler_accessor! {
        /// Creates a GraphQL API handler for this client.
        ///
        /// Provides queries and mutations via a single POST endpoint.
        #[cfg(feature = "graphql")]
        pub fn graphql -> crate::api::graphql::GraphqlHandler<A>
    }

    handler_accessor! {
        /// Creates an Apex REST API handler for this client.
        ///
        /// Provides generic HTTP access to custom `/services/apexrest/` endpoints.
        #[cfg(feature = "apex_rest")]
        pub fn apex_rest -> crate::api::apex_rest::ApexRestHandler<A>
    }

    handler_accessor! {
        /// Creates a CPQ API handler for this client.
        ///
        /// Provides typed access to the Salesforce CPQ ServiceRouter.
        #[cfg(feature = "cpq")]
        pub fn cpq -> crate::api::cpq::CpqHandler<A>
    }

    handler_accessor! {
        /// Creates a Consent & Portability API handler for this client.
        ///
        /// Provides consent status checks and GDPR/CCPA data portability.
        #[cfg(feature = "consent")]
        pub fn consent -> crate::api::consent::ConsentHandler<A>
    }

    handler_accessor! {
        /// Creates a Models API handler (Einstein Models / LLM gateway on api.salesforce.com).
        #[cfg(feature = "models")]
        pub fn models -> crate::api::models::ModelsHandler<A>
    }

    handler_accessor! {
        /// Creates an Agentforce Agent API handler (api.salesforce.com/einstein/ai-agent).
        #[cfg(feature = "agent_api")]
        pub fn agents -> crate::api::agent_api::AgentHandler<A>
    }

    handler_accessor! {
        /// Creates an Analytics (Reports & Dashboards) API handler for this client.
        ///
        /// Provides report execution/metadata and dashboard operations via
        /// `/services/data/vXX.X/analytics/`.
        #[cfg(feature = "analytics")]
        pub fn analytics -> crate::api::analytics::AnalyticsHandler<A>
    }

    handler_accessor! {
        /// Creates a SOAP Partner API handler for this client.
        ///
        /// Provides the classic untyped SOAP calls (CRUD, query, search,
        /// describe, and utility calls) reusing the client's OAuth token in the
        /// SOAP `SessionHeader`.
        #[cfg(feature = "soap")]
        pub fn soap -> crate::api::soap::SoapHandler<A>
    }

    handler_accessor! {
        /// Creates a Metadata API handler for this client.
        ///
        /// Deploys and retrieves metadata zip files over
        /// `/services/Soap/m/{version}`, with status polling.
        #[cfg(feature = "metadata")]
        pub fn metadata -> crate::api::metadata::MetadataHandler<A>
    }

    handler_accessor! {
        /// Creates an API Catalog handler for this client (v68.0+).
        ///
        /// Manages the MCP server registry and the REST APIs (v69.0+) under
        /// `/services/data/vXX.X/api-catalog/`.
        #[cfg(feature = "api_catalog")]
        pub fn api_catalog -> crate::api::api_catalog::ApiCatalogHandler<A>
    }

    handler_accessor! {
        /// Creates a Prompt Template generations handler for this client.
        ///
        /// Runs Prompt Builder templates through
        /// `/services/data/vXX.X/einstein/prompt-templates/`.
        #[cfg(feature = "prompt_templates")]
        pub fn prompt_templates -> crate::api::prompt_templates::PromptTemplatesHandler<A>
    }

    handler_accessor! {
        /// Creates an Invocable Actions handler for this client.
        ///
        /// Lists, describes and invokes standard and custom actions through
        /// `/services/data/vXX.X/actions/`.
        #[cfg(feature = "invocable_actions")]
        pub fn actions -> crate::api::actions::ActionsHandler<A>
    }

    handler_accessor! {
        /// Creates an Agentforce Testing API handler for this client.
        ///
        /// Runs agent test suites and conversational tests through
        /// `/services/data/vXX.X/einstein/ai-evaluations/` and `ai-testing/`.
        #[cfg(feature = "agent_testing")]
        pub fn agent_tests -> crate::api::agent_testing::AgentTestingHandler<A>
    }

    handler_accessor! {
        /// Creates a Streaming API (CometD) handler for this client.
        ///
        /// Subscribes to PushTopics, generic, platform and change events
        /// over `/cometd/{version}` long polling.
        #[cfg(feature = "streaming")]
        pub fn streaming -> crate::api::streaming::StreamingHandler<A>
    }

    /// Saves any number of records of a derived struct, and reports on each one.
    ///
    /// A record with an `Id` is updated, and one without is created. `None` leaves a
    /// field alone. Up to 2,000 records go through sObject Collections, 200 for each
    /// request, and more go through Bulk API 2.0. Records that fail because a row is
    /// locked are sent again.
    ///
    /// ```no_run
    /// # #[cfg(feature = "macros")]
    /// # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> force::error::Result<()> {
    /// use force::SObject;
    ///
    /// #[derive(serde::Serialize, SObject)]
    /// #[serde(rename_all = "PascalCase")]
    /// struct Account {
    ///     id: Option<String>,
    ///     name: String,
    ///     #[serde(rename = "Erp_Id__c")]
    ///     erp_id: String,
    /// }
    ///
    /// let accounts = [Account { id: None, name: "Acme".into(), erp_id: "A-1".into() }];
    /// let report = client.save(&accounts).await?;
    /// for failure in report.failed() {
    ///     eprintln!("{}: {}", failure.record.name, failure.message);
    /// }
    ///
    /// // Match by an external ID instead:
    /// client.save(&accounts).upsert_by("Erp_Id__c").await?;
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "bulk")]
    pub fn save<'r, T>(&self, records: &'r [T]) -> crate::api::save::Save<'r, T, A>
    where
        T: crate::api::SObject + serde::Serialize + Sync,
    {
        crate::api::save::Save::new(self.bulk(), records)
    }

    /// Creates records together with their `#[force(children)]` records.
    ///
    /// Each record and everything below it is created as a whole or not at all, and one
    /// bad record does not stop the others. The records are sent 200 at a time, children
    /// included. IDs in the records are ignored: every record is new.
    ///
    /// Salesforce creates at most 200 records, 5 levels and 5 types together, so a record
    /// with more below it is reported as not processed.
    ///
    /// This API cannot link a parent by external ID, so the IDs for `#[force(lookup)]`
    /// fields are read first: a describe of both objects and a query. A record whose
    /// parent is not found, or found twice, is reported as not processed.
    ///
    /// ```no_run
    /// # #[cfg(feature = "macros")]
    /// # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> force::error::Result<()> {
    /// use force::SObject;
    /// use force::types::QueryResult;
    ///
    /// #[derive(serde::Serialize, SObject)]
    /// #[serde(rename_all = "PascalCase")]
    /// struct Contact {
    ///     last_name: String,
    /// }
    ///
    /// #[derive(serde::Serialize, SObject)]
    /// #[serde(rename_all = "PascalCase")]
    /// struct Account {
    ///     name: String,
    ///     #[force(children)]
    ///     contacts: QueryResult<Contact>,
    /// }
    ///
    /// let contacts = vec![Contact { last_name: "Doe".into() }];
    /// let accounts = [Account { name: "Acme".into(), contacts: contacts.into() }];
    /// let report = client.insert_nested(&accounts).await?;
    /// for (path, id) in report.child_ids(0) {
    ///     println!("{path} is {id}"); // Contacts[0] is 003...
    /// }
    /// for failure in report.failed() {
    ///     eprintln!("{}: {}", failure.record.name, failure.message);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error, and creates nothing, if a record does not serialize to a JSON
    /// object, if a lookup does not fit the org, or if its parents cannot be read. A record that Salesforce refuses is not an error: see
    /// [`SaveReport::failed`](crate::api::save::SaveReport::failed).
    #[cfg(feature = "composite")]
    pub async fn insert_nested<'r, T>(
        &self,
        records: &'r [T],
    ) -> crate::error::Result<crate::api::save::SaveReport<'r, T>>
    where
        T: crate::api::SObject + serde::Serialize + Sync,
    {
        crate::api::save::insert_nested(self.composite(), &self.rest(), records).await
    }

    /// Compares a derived struct with the org, and lists what will not work.
    ///
    /// It finds fields that are missing or that the user cannot see, wrong Rust types,
    /// fields that need an `Option`, fields that cannot be written, and required fields
    /// that the struct does not set. Parents, children and lookups are checked too.
    ///
    /// Run it in a test against a sandbox, or when your program starts. It reads one
    /// describe for each object.
    ///
    /// ```no_run
    /// # #[cfg(feature = "macros")]
    /// # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> force::error::Result<()> {
    /// use force::SObject;
    /// use force::api::check::Usage;
    ///
    /// #[derive(serde::Deserialize, SObject)]
    /// #[serde(rename_all = "PascalCase")]
    /// struct Account {
    ///     name: String,
    ///     annual_revenue: Option<i64>,
    /// }
    ///
    /// let report = client.check::<Account>().await?;
    /// // Account: 1 problem
    /// // - AnnualRevenue is a currency field, which an integer cannot read; use `f64` (read)
    /// println!("{report}");
    /// // A struct that is only for queries need not be writable:
    /// assert_eq!(report.affecting(Usage::Read).count(), 1);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if a describe request fails, for example because the object does
    /// not exist or the user cannot see it.
    #[cfg(feature = "rest")]
    pub async fn check<T: crate::api::SObject>(
        &self,
    ) -> crate::error::Result<crate::api::check::StructReport> {
        crate::api::check::check::<T, A>(&self.rest()).await
    }

    /// Creates a Data Cloud API handler for this client.
    ///
    /// The Data Cloud handler provides access to the Salesforce Data Cloud
    /// REST Connect API, which uses a separate tenant endpoint and
    /// token exchange flow.
    ///
    /// # Errors
    ///
    /// Returns `ConfigError::MissingValue` if the client was not built with
    /// `.with_data_cloud()`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// # use force::client::builder;
    /// # let auth = force::auth::ClientCredentials::new_production("client-id", "client-secret");
    /// use force::auth::DataCloudConfig;
    ///
    /// let client = builder()
    ///     .authenticate(auth)
    ///     .with_data_cloud(DataCloudConfig::default())
    ///     .build()
    ///     .await?;
    ///
    /// let dc = client.data_cloud()?;
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "data_cloud")]
    pub fn data_cloud(&self) -> crate::error::Result<crate::api::data_cloud::DataCloudHandler<A>> {
        let dc = self.dc_session.as_ref().ok_or_else(|| {
            crate::error::ForceError::Config(crate::error::ConfigError::MissingValue(
                "Data Cloud not configured — call .with_data_cloud() on the builder".into(),
            ))
        })?;
        Ok(crate::api::data_cloud::DataCloudHandler::new(Arc::clone(
            dc,
        )))
    }

    /// Access the Account Engagement (Pardot) API v5 for the given business unit.
    ///
    /// `business_unit_id` is the 18-char `0Uv…` Account Engagement Business Unit ID,
    /// sent as the required `Pardot-Business-Unit-Id` header on every request.
    ///
    /// The handler targets `https://pi.pardot.com` (production/training) or
    /// `https://pi.demo.pardot.com` (sandbox/demo/developer), derived from the
    /// client [`Environment`](crate::config::Environment). Use
    /// [`AccountEngagementHandler::with_host`](crate::api::account_engagement::AccountEngagementHandler::with_host)
    /// to override the host for a custom domain or a mock server.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> Result<(), Box<dyn std::error::Error>> {
    /// let ae = client.account_engagement("0Uv000000000001AAA");
    /// let prospects = ae
    ///     .query_prospects("id,email,firstName,lastName", &[("limit", "50")])
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "account_engagement")]
    #[must_use]
    pub fn account_engagement(
        &self,
        business_unit_id: impl Into<String>,
    ) -> crate::api::account_engagement::AccountEngagementHandler<A> {
        crate::api::account_engagement::AccountEngagementHandler::new(
            Arc::clone(&self.inner),
            business_unit_id.into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::Must;

    #[test]
    fn test_builder_creates_noauth_state() {
        let _builder = builder();
        // Check that the builder is initialized properly.
    }

    #[tokio::test]
    async fn test_force_client_clone() {
        let auth = MockAuthenticator::new("test_token", "https://test.salesforce.com");
        let client = builder().authenticate(auth).build().await.must();

        let cloned_client = client.clone();

        // Assert that the cloned client points to the same underlying Arc
        let s1 = client.session();
        let s2 = cloned_client.session();
        assert!(Arc::ptr_eq(&s1, &s2));
    }
}
