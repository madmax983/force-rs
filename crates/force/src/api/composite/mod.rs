//! Composite API resources.
//!
//! The Composite resource is an enhanced REST API that allows you to execute
//! sequential and dependent requests in a single call.
//!
//! This module provides the `CompositeHandler` which serves as the entry point
//! for composite operations like `batch` and `graph`.

pub(crate) mod batch;
#[cfg(feature = "composite_graph")]
pub(crate) mod graph;
#[cfg(feature = "composite")]
pub(crate) mod query_batch;
#[cfg(feature = "composite")]
pub(crate) mod soql_mass_op;
pub(crate) mod tree;

pub use batch::{BatchRequest, BatchResponse, BatchSubResponse};
#[cfg(feature = "composite_graph")]
pub use graph::{
    CompositeGraphRequest, Graph, GraphErrorResponse, GraphRequest, GraphResponse, GraphResult,
    GraphSubResponse,
};
#[cfg(feature = "composite")]
pub use query_batch::{BatchOp, BatchStats, QueryBatch};
#[cfg(feature = "composite")]
pub use soql_mass_op::SoqlMassOp;
pub use tree::{
    MAX_TREE_DEPTH, MAX_TREE_RECORDS, MAX_TREE_TYPES, SObjectTree, TreeRequest, TreeResponse,
    TreeResult,
};

use crate::auth::Authenticator;
use crate::session::Session;
use std::sync::Arc;

/// Composite API handler for Salesforce.
///
/// Provides access to the Composite API resources.
#[derive(Debug)]
pub struct CompositeHandler<A: Authenticator> {
    pub(crate) inner: Arc<Session<A>>,
}

impl<A: Authenticator> Clone for CompositeHandler<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<A: Authenticator> CompositeHandler<A> {
    /// Creates a new Composite handler.
    #[must_use]
    pub(crate) fn new(inner: Arc<Session<A>>) -> Self {
        Self { inner }
    }

    /// Creates a new batch request.
    ///
    /// A batch request can contain up to 25 subrequests. Subrequests are independent
    /// and can be of different types (GET, POST, PATCH, DELETE).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> Result<(), Box<dyn std::error::Error>> {
    /// use serde_json::json;
    ///
    /// let results = client
    ///     .composite()
    ///     .batch()
    ///     .get("Account", "001000000000001AAA")?
    ///     .post("Contact", json!({"LastName": "Doe"}))?
    ///     .execute()
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn batch(&self) -> batch::BatchRequest<A> {
        batch::BatchRequest::new(self.clone())
    }

    /// Creates an sObject Tree request that inserts `sobject` root records
    /// with nested children in one atomic call (`composite/tree/{sobject}`).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> Result<(), Box<dyn std::error::Error>> {
    /// use force::api::composite::SObjectTree;
    ///
    /// let ids = client
    ///     .composite()
    ///     .tree("Account")
    ///     .record(
    ///         SObjectTree::new("Account", "acct1")
    ///             .field("Name", "Acme")
    ///             .child("Contacts", SObjectTree::new("Contact", "c1").field("LastName", "Doe")),
    ///     )
    ///     .execute()
    ///     .await?
    ///     .into_ids()?;
    /// println!("contact id: {}", ids["c1"]);
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn tree(&self, sobject: impl Into<String>) -> tree::TreeRequest<A> {
        tree::TreeRequest::new(self.clone(), sobject.into())
    }

    /// Creates a new graph request.
    ///
    /// The Composite Graph API allows you to execute complex, dependent requests
    /// (up to 500 nodes) in a single call.
    #[cfg(feature = "composite_graph")]
    #[must_use]
    pub fn graph(&self) -> graph::CompositeGraphRequest<A> {
        graph::CompositeGraphRequest::new(self.clone())
    }
}
