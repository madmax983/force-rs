//! Salesforce Metadata API handler (deploy and retrieve).
//!
//! The [Metadata API] moves metadata as zip files over SOAP at
//! `/services/Soap/m/{version}`. Both operations are asynchronous: a call
//! returns an [`AsyncProcessId`], and its status is polled until done.
//! [`deploy_and_wait`](MetadataHandler::deploy_and_wait) and
//! [`retrieve_and_wait`](MetadataHandler::retrieve_and_wait) do the polling.
//! The [`zip`] module packs a source directory and unpacks a retrieved zip.
//!
//! The client's OAuth token goes in the `SessionHeader`. An
//! `INVALID_SESSION_ID` fault refreshes the token and retries once.
//!
//! # Feature flag
//!
//! Requires the `metadata` feature (which enables `soap`).
//!
//! # Usage
//!
//! ```no_run
//! # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> Result<(), Box<dyn std::error::Error>> {
//! use force::api::metadata::{
//!     DeployOptions, MetadataPollPolicy, PackageTypeMembers, RetrieveRequest, TestLevel, zip,
//! };
//!
//! let md = client.metadata();
//!
//! // Retrieve every Apex class and unpack it.
//! let request = RetrieveRequest::unpackaged(vec![PackageTypeMembers::new("ApexClass", ["*"])]);
//! let retrieved = md.retrieve_and_wait(&request, MetadataPollPolicy::default()).await?;
//! if let Some(bytes) = &retrieved.zip_file {
//!     zip::unzip_to_dir(bytes, "backup/", zip::UnzipLimits::default())?;
//! }
//!
//! // Validate a deployment from a source directory with package.xml at its root.
//! let package = zip::zip_dir("src/")?;
//! let options = DeployOptions {
//!     check_only: Some(true),
//!     single_package: Some(true),
//!     test_level: Some(TestLevel::RunLocalTests),
//!     ..DeployOptions::default()
//! };
//! let result = md.deploy_and_wait(&package, &options, MetadataPollPolicy::default()).await?;
//! println!("validated {} components", result.number_components_deployed);
//! # Ok(())
//! # }
//! ```
//!
//! [Metadata API]: https://developer.salesforce.com/docs/atlas.en-us.api_meta.meta/api_meta/

pub(crate) mod error;
pub(crate) mod types;
pub(crate) mod wire;
pub mod zip;

pub use error::MetadataError;
pub use types::{
    AsyncProcessId, CancelDeployResult, DeployDetails, DeployMessage, DeployOptions, DeployResult,
    DeployStatus, FileProperties, PackageTypeMembers, RetrieveMessage, RetrieveRequest,
    RetrieveResult, RetrieveStatus, RunTestFailure, RunTestsResult, TestLevel,
};

use crate::api::soap::SoapFault;
use crate::error::{ForceError, HttpError, Result};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// `Content-Type` for SOAP 1.1.
const CONTENT_TYPE: &str = "text/xml; charset=UTF-8";
/// `SOAPAction` header; required but ignored.
const SOAP_ACTION: &str = "\"\"";
/// Largest response read into memory (200 MiB, room for a base64 zip).
const BODY_CAP_BYTES: usize = 200 * 1024 * 1024;

/// Polling schedule for the `*_and_wait` methods.
///
/// Polls start at `initial_interval` and double up to `max_interval`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetadataPollPolicy {
    /// First wait between status checks.
    pub initial_interval: Duration,
    /// Longest wait between status checks.
    pub max_interval: Duration,
    /// Stop waiting after this long and return [`MetadataError::Timeout`].
    /// The job keeps running on Salesforce.
    pub timeout: Duration,
}

impl Default for MetadataPollPolicy {
    fn default() -> Self {
        Self {
            initial_interval: Duration::from_secs(1),
            max_interval: Duration::from_secs(15),
            timeout: Duration::from_hours(1),
        }
    }
}

impl MetadataPollPolicy {
    /// Wait before poll number `attempt` (0-based): `initial * 2^attempt`,
    /// capped at `max_interval`.
    #[must_use]
    pub fn interval_for(&self, attempt: u32) -> Duration {
        let factor = 1u32.checked_shl(attempt.min(31)).unwrap_or(u32::MAX);
        self.initial_interval
            .checked_mul(factor)
            .unwrap_or(self.max_interval)
            .min(self.max_interval)
    }
}

/// The result of one SOAP round trip, before session-retry handling.
enum Dispatch {
    Ok(String),
    Fault(SoapFault),
    InvalidSession(SoapFault),
}

/// Handler for the Salesforce Metadata API.
///
/// Obtain one from [`ForceClient::metadata`](crate::client::ForceClient::metadata).
#[derive(Debug)]
pub struct MetadataHandler<A: crate::auth::Authenticator> {
    inner: Arc<crate::session::Session<A>>,
}

impl<A: crate::auth::Authenticator> Clone for MetadataHandler<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<A: crate::auth::Authenticator> MetadataHandler<A> {
    /// Creates a handler on the client's session.
    #[must_use]
    pub(crate) fn new(inner: Arc<crate::session::Session<A>>) -> Self {
        Self { inner }
    }

    /// The configured API version without the `v` prefix, like `68.0`.
    fn version(&self) -> Result<&str> {
        let configured = self.inner.config.api_version.as_str();
        if crate::types::ApiVersion::is_latest_alias(configured) {
            return Err(crate::error::ForceError::InvalidInput(
                "the Metadata API needs a numeric api_version (for example v68.0); 'latest' is a REST alias"
                    .to_string(),
            ));
        }
        Ok(configured.trim_start_matches('v'))
    }

    fn endpoint(&self, instance_url: &str) -> Result<String> {
        Ok(format!(
            "{}/services/Soap/m/{}",
            instance_url.trim_end_matches('/'),
            self.version()?
        ))
    }

    /// Sends an operation body. Retries once after refreshing the token on
    /// `INVALID_SESSION_ID`, since SOAP reports it as a fault, not a 401.
    async fn send(&self, body: &str) -> Result<String> {
        match self.dispatch(body).await? {
            Dispatch::Ok(text) => Ok(text),
            Dispatch::Fault(fault) => Err(fault.into()),
            Dispatch::InvalidSession(_) => {
                self.inner.token_manager.force_refresh().await?;
                match self.dispatch(body).await? {
                    Dispatch::Ok(text) => Ok(text),
                    Dispatch::Fault(fault) | Dispatch::InvalidSession(fault) => Err(fault.into()),
                }
            }
        }
    }

    async fn dispatch(&self, body: &str) -> Result<Dispatch> {
        let token = self.inner.token_manager.get_token_arc().await?;
        let url = self.endpoint(token.instance_url())?;
        let envelope = wire::build_envelope(token.bearer_secret("Metadata SOAP")?, body);
        let request = self
            .inner
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, CONTENT_TYPE)
            .header("SOAPAction", SOAP_ACTION)
            .body(envelope)
            .build()
            .map_err(HttpError::from)?;
        let response = self.inner.execute_request(request).await?;
        let status = response.status();
        let text = crate::http::error::read_capped_body(response, BODY_CAP_BYTES).await?;

        if let Some(fault) = crate::api::soap::fault::parse_fault(&text) {
            return Ok(if fault.is_invalid_session() {
                Dispatch::InvalidSession(fault)
            } else {
                Dispatch::Fault(fault)
            });
        }
        if !status.is_success() {
            return Err(
                crate::http::error::status_error_for_url(status.as_u16(), text, &url).into(),
            );
        }
        Ok(Dispatch::Ok(text))
    }

    // ─── Deploy ─────────────────────────────────────────────────────────

    /// Starts a deployment of a zip (`deploy`).
    ///
    /// # Errors
    ///
    /// Returns an error if the call fails or the response has no valid ID.
    pub async fn deploy(&self, zip: &[u8], options: &DeployOptions) -> Result<AsyncProcessId> {
        let xml = self.send(&wire::deploy_body(zip, options)).await?;
        wire::parse_async_id(&xml)
    }

    /// Reads a deployment's status (`checkDeployStatus`).
    ///
    /// `include_details` adds component and test results.
    ///
    /// # Errors
    ///
    /// Returns an error if the call fails or the response cannot be parsed.
    pub async fn check_deploy_status(
        &self,
        id: &AsyncProcessId,
        include_details: bool,
    ) -> Result<DeployResult> {
        let xml = self
            .send(&wire::check_deploy_status_body(id, include_details))
            .await?;
        wire::parse_deploy_result(&xml)
    }

    /// Requests cancellation of a deployment (`cancelDeploy`).
    ///
    /// # Errors
    ///
    /// Returns an error if the call fails or the response cannot be parsed.
    pub async fn cancel_deploy(&self, id: &AsyncProcessId) -> Result<CancelDeployResult> {
        let xml = self.send(&wire::cancel_deploy_body(id)).await?;
        wire::parse_cancel_deploy(&xml)
    }

    /// Quick-deploys a validation that passed in the last 10 days
    /// (`deployRecentValidation`), without re-running tests.
    ///
    /// # Errors
    ///
    /// Returns an error if the call fails or the response has no valid ID.
    pub async fn deploy_recent_validation(
        &self,
        validation_id: &AsyncProcessId,
    ) -> Result<AsyncProcessId> {
        let xml = self
            .send(&wire::deploy_recent_validation_body(validation_id))
            .await?;
        wire::parse_async_id(&xml)
    }

    /// Polls a deployment until it finishes, then returns its full result.
    ///
    /// # Errors
    ///
    /// - [`MetadataError::DeployFailed`] when the deployment ends without
    ///   success. It carries the result with component and test failures.
    /// - [`MetadataError::Timeout`] when `policy.timeout` passes first.
    /// - Any error of the underlying calls.
    pub async fn poll_deploy(
        &self,
        id: &AsyncProcessId,
        policy: MetadataPollPolicy,
    ) -> Result<DeployResult> {
        let started = Instant::now();
        let mut attempt = 0u32;
        loop {
            let status = within(id, started, policy, self.check_deploy_status(id, false)).await?;
            if status.is_done() {
                break;
            }
            wait_or_timeout(id, started, policy, attempt).await?;
            attempt = attempt.saturating_add(1);
        }
        let result = within(id, started, policy, self.check_deploy_status(id, true)).await?;
        if result.success {
            Ok(result)
        } else {
            Err(MetadataError::DeployFailed(Box::new(result)).into())
        }
    }

    /// Deploys a zip and waits for the result. See [`poll_deploy`](Self::poll_deploy).
    ///
    /// # Errors
    ///
    /// See [`deploy`](Self::deploy) and [`poll_deploy`](Self::poll_deploy).
    pub async fn deploy_and_wait(
        &self,
        zip: &[u8],
        options: &DeployOptions,
        policy: MetadataPollPolicy,
    ) -> Result<DeployResult> {
        let id = self.deploy(zip, options).await?;
        self.poll_deploy(&id, policy).await
    }

    // ─── Retrieve ───────────────────────────────────────────────────────

    /// Starts a retrieve (`retrieve`).
    ///
    /// # Errors
    ///
    /// Returns an error if the call fails or the response has no valid ID.
    pub async fn retrieve(&self, request: &RetrieveRequest) -> Result<AsyncProcessId> {
        let body = wire::retrieve_body(request, self.version()?);
        let xml = self.send(&body).await?;
        wire::parse_async_id(&xml)
    }

    /// Reads a retrieve's status (`checkRetrieveStatus`).
    ///
    /// With `include_zip`, a finished retrieve returns its zip. Salesforce
    /// may delete the result after handing out the zip, so ask for it once.
    ///
    /// # Errors
    ///
    /// Returns an error if the call fails or the response cannot be parsed.
    pub async fn check_retrieve_status(
        &self,
        id: &AsyncProcessId,
        include_zip: bool,
    ) -> Result<RetrieveResult> {
        let xml = self
            .send(&wire::check_retrieve_status_body(id, include_zip))
            .await?;
        wire::parse_retrieve_result(&xml)
    }

    /// Polls a retrieve until it finishes, then fetches the zip once.
    ///
    /// # Errors
    ///
    /// - [`MetadataError::RetrieveFailed`] when the retrieve fails.
    /// - [`MetadataError::Timeout`] when `policy.timeout` passes first.
    /// - Any error of the underlying calls.
    pub async fn poll_retrieve(
        &self,
        id: &AsyncProcessId,
        policy: MetadataPollPolicy,
    ) -> Result<RetrieveResult> {
        let started = Instant::now();
        let mut attempt = 0u32;
        loop {
            let status = within(id, started, policy, self.check_retrieve_status(id, false)).await?;
            if status.is_done() {
                if !status.success && status.status == RetrieveStatus::Failed {
                    return Err(MetadataError::RetrieveFailed(Box::new(status)).into());
                }
                break;
            }
            wait_or_timeout(id, started, policy, attempt).await?;
            attempt = attempt.saturating_add(1);
        }
        let result = within(id, started, policy, self.check_retrieve_status(id, true)).await?;
        if result.success || result.status == RetrieveStatus::Succeeded {
            Ok(result)
        } else {
            Err(MetadataError::RetrieveFailed(Box::new(result)).into())
        }
    }

    /// Starts a retrieve and waits for its zip. See [`poll_retrieve`](Self::poll_retrieve).
    ///
    /// # Errors
    ///
    /// See [`retrieve`](Self::retrieve) and [`poll_retrieve`](Self::poll_retrieve).
    pub async fn retrieve_and_wait(
        &self,
        request: &RetrieveRequest,
        policy: MetadataPollPolicy,
    ) -> Result<RetrieveResult> {
        let id = self.retrieve(request).await?;
        self.poll_retrieve(&id, policy).await
    }
}

/// The timeout error for `id`, with the time waited so far.
fn timed_out(id: &AsyncProcessId, started: Instant) -> ForceError {
    MetadataError::Timeout {
        id: id.clone(),
        waited: started.elapsed(),
    }
    .into()
}

/// Runs one status call, failing with [`MetadataError::Timeout`] if the
/// policy deadline passes before it answers.
async fn within<T>(
    id: &AsyncProcessId,
    started: Instant,
    policy: MetadataPollPolicy,
    call: impl Future<Output = Result<T>>,
) -> Result<T> {
    let remaining = policy.timeout.saturating_sub(started.elapsed());
    tokio::time::timeout(remaining, call)
        .await
        .unwrap_or_else(|_| Err(timed_out(id, started)))
}

/// Sleeps before the next poll. Fails at once when the next poll would
/// start at or after the deadline, since it could not report in time.
async fn wait_or_timeout(
    id: &AsyncProcessId,
    started: Instant,
    policy: MetadataPollPolicy,
    attempt: u32,
) -> Result<()> {
    let remaining = policy.timeout.saturating_sub(started.elapsed());
    let wait = policy.interval_for(attempt);
    if wait >= remaining {
        return Err(timed_out(id, started));
    }
    tokio::time::sleep(wait).await;
    Ok(())
}

#[cfg(test)]
mod tests;
