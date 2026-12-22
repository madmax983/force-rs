#![allow(clippy::redundant_pub_crate)]
#![allow(clippy::module_name_repetitions)]
#![allow(clippy::missing_errors_doc)]
#![allow(clippy::doc_markdown)]
#![allow(clippy::must_use_candidate)]
#![allow(clippy::missing_const_for_fn)]
#![allow(clippy::option_if_let_else)]
#![allow(clippy::similar_names)]
//! Salesforce Marketing Cloud Engagement REST API client.
//!
//! For Marketing Cloud Engagement (formerly ExactTarget). It does not depend on
//! `force`, because Marketing Cloud auth is different: per-tenant auth
//! subdomain, Installed-Package JSON client credentials, ~20-minute tokens with
//! no refresh token, and business-unit (MID) tenancy.
//!
//! # Quick start
//!
//! ```no_run
//! use force_marketingcloud::{MarketingCloudClient, Recipient, SendEmailRequest};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let client = MarketingCloudClient::builder()
//!     .tenant_subdomain("mc9xxxxxxxxxxxxxxxx")
//!     .client_credentials("client-id", "client-secret")
//!     .account_id("1234567") // optional default business unit (MID)
//!     .build()?;
//!
//! let request = SendEmailRequest::new(
//!     "transactional_welcome",
//!     Recipient::new("contact-001", "jane@example.com"),
//! );
//! let response = client.transactional().send_email("MSG-KEY-123", &request).await?;
//! println!("request id: {:?}", response.request_id);
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

/// API surface handlers (transactional, assets, automations, contacts, data extensions, journeys, packages).
pub(crate) mod api;
/// Authentication: Installed-Package credentials, tokens, and the token manager.
pub(crate) mod auth;
/// The client and its builder.
pub(crate) mod client;
/// Error types.
pub(crate) mod error;
/// Shared types used across API handlers.
pub(crate) mod types;

/// Returns the crate version for smoke tests and runtime diagnostics.
#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub use api::assets::{Asset, AssetType, AssetsHandler};
pub use api::automations::{
    Automation, AutomationActivity, AutomationRef, AutomationStep, AutomationsHandler,
};
pub use api::contacts::{Contact, ContactsHandler};
pub use api::data_extensions::{AsyncRowsResponse, DataExtensionsHandler, Row};
pub use api::journeys::{FireEventResponse, InteractionEvent, Journey, JourneysHandler};
pub use api::packages::{
    CreatePackagingJobResponse, PackagesHandler, PackagingJob, PackagingJobQuery,
    PackagingJobRequest, PackagingJobStatus, PackagingWarning,
};
#[cfg(feature = "soap")]
pub use api::soap::{
    Filter, LogicalOperator, MAX_RETRIEVE_PAGES, ObjectDefinition, ObjectResult,
    PropertyDefinition, RetrievePage, RetrieveRequest, SaveResponse, SimpleOperator, SoapHandler,
    SoapObject, SoapValue,
};
pub use api::transactional::{
    MessageResponseItem, Recipient, SendEmailRequest, SendMessageResponse, SendSmsRequest,
    TransactionalHandler,
};
pub use auth::{
    AccessToken, Authenticator, InstalledPackageCredentials, TokenManager, TokenResponse,
};
pub use client::{MarketingCloudClient, MarketingCloudClientBuilder};
pub use error::{MarketingCloudError, Result};
pub use types::{Attributes, Paged};

/// Re-export of [`jiff`], the date/time library used in this crate's public API
/// (for example token expiry timestamps), so callers don't need to keep a
/// matching `jiff` version in their own manifest.
pub use jiff;
