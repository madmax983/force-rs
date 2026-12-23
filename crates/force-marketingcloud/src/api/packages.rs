//! Package Manager API: build and download packages of configured components.

use crate::client::MarketingCloudClient;
use crate::error::Result;
use crate::types::Paged;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use url::form_urlencoded;

/// Request body for [`PackagesHandler::create_job`].
#[derive(Debug, Clone, Serialize)]
pub struct PackagingJobRequest {
    /// The package name shown in Package Manager (1 to 256 characters).
    #[serde(rename = "packagingDefinitionName")]
    pub name: String,

    /// Entity ids to package, grouped by entity type.
    #[serde(rename = "selectedEntities")]
    pub selected_entities: BTreeMap<String, Vec<String>>,

    /// An external key for the job (up to 256 characters). If a job already has
    /// this key, Marketing Cloud returns that job and does not start another.
    #[serde(rename = "customerKey", skip_serializing_if = "Option::is_none")]
    pub customer_key: Option<String>,
}

impl PackagingJobRequest {
    /// Creates a request for a package called `name`, with nothing selected.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            selected_entities: BTreeMap::new(),
            customer_key: None,
        }
    }

    /// Adds entities of one type to the package.
    ///
    /// Entity types include `assets`, `attributeGroups`, `automations`,
    /// `categories`, `cloudPageCollections`, `dataExtensions`, `journeys`,
    /// `journeyTemplates`, `sendDefinitions`, `sharedDataExtensions` and
    /// `triggeredSendDefinitions`. Ids are strings, numeric asset ids too.
    #[must_use]
    pub fn select<I>(mut self, entity_type: impl Into<String>, ids: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        self.selected_entities
            .entry(entity_type.into())
            .or_default()
            .extend(ids.into_iter().map(Into::into));
        self
    }

    /// Sets the external key, which makes the request safe to repeat.
    #[must_use]
    pub fn customer_key(mut self, key: impl Into<String>) -> Self {
        self.customer_key = Some(key.into());
        self
    }
}

/// The status of a packaging job.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub enum PackagingJobStatus {
    /// Marketing Cloud is still building the package.
    Pending,

    /// The package is ready to download.
    Completed,

    /// The package could not be built.
    Failed,

    /// A status that this crate does not know.
    #[serde(untagged)]
    Other(String),
}

impl PackagingJobStatus {
    /// The status as Marketing Cloud spells it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Pending => "Pending",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Other(status) => status,
        }
    }

    /// Whether the job is over (`Completed` or `Failed`).
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

/// A packaging job.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct PackagingJob {
    /// The job id.
    pub id: i64,

    /// The job status.
    pub status: PackagingJobStatus,

    /// When the job was created (ISO 8601).
    #[serde(rename = "createdDate")]
    pub created_date: String,

    /// The name and selection at the time of the request, as a JSON string.
    #[serde(rename = "definitionSnapshot")]
    pub definition_snapshot: String,

    /// When the package was completed (ISO 8601).
    #[serde(rename = "packagedDate", default)]
    pub packaged_date: Option<String>,

    /// When the package can be purged (ISO 8601): 24 hours after `packaged_date`.
    #[serde(rename = "expireDate", default)]
    pub expire_date: Option<String>,

    /// The external key, if the request set one.
    #[serde(rename = "customerKey", default)]
    pub customer_key: Option<String>,

    /// Problems that did not stop the package.
    #[serde(default)]
    pub warnings: Vec<PackagingWarning>,
}

/// A problem that did not stop a [`PackagingJob`].
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct PackagingWarning {
    /// The kind of problem.
    pub code: String,

    /// What happened.
    pub message: String,

    /// The entity type it applies to (e.g. `"automations"`).
    #[serde(rename = "elementType")]
    pub element_type: String,
}

/// Response of [`PackagesHandler::create_job`].
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct CreatePackagingJobResponse {
    /// The new job, or the existing one with the same customer key.
    pub job: PackagingJob,

    /// `true` if the customer key matched an existing job.
    #[serde(rename = "isDeduplicated")]
    pub is_deduplicated: bool,
}

/// Paging and filter for [`PackagesHandler::list_jobs`].
#[derive(Debug, Clone, Default)]
pub struct PackagingJobQuery {
    page: Option<u32>,
    page_size: Option<u32>,
    status: Option<PackagingJobStatus>,
}

impl PackagingJobQuery {
    /// Selects the first page (50 jobs) of every status.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the page number, from 1.
    #[must_use]
    pub const fn page(mut self, page: u32) -> Self {
        self.page = Some(page);
        self
    }

    /// Sets the number of jobs on a page (1 to 200).
    #[must_use]
    pub const fn page_size(mut self, page_size: u32) -> Self {
        self.page_size = Some(page_size);
        self
    }

    /// Keeps only jobs with this status.
    #[must_use]
    pub fn status(mut self, status: PackagingJobStatus) -> Self {
        self.status = Some(status);
        self
    }

    /// The request path with its query string.
    fn path(&self) -> String {
        let mut parts = Vec::new();
        if let Some(page) = self.page {
            parts.push(format!("$page={page}"));
        }
        if let Some(page_size) = self.page_size {
            parts.push(format!("$pagesize={page_size}"));
        }
        if let Some(status) = &self.status {
            let value: String =
                form_urlencoded::byte_serialize(status.as_str().as_bytes()).collect();
            parts.push(format!("status={value}"));
        }
        if parts.is_empty() {
            JOBS.to_string()
        } else {
            format!("{JOBS}?{}", parts.join("&"))
        }
    }
}

const JOBS: &str = "packaging/v1/packaging/jobs";

/// Handler for the Package Manager API.
///
/// A job builds the package in the background: create it, poll
/// [`get_job`](Self::get_job) until the status
/// [`is_terminal`](PackagingJobStatus::is_terminal), then
/// [`download`](Self::download) within 24 hours. The API cannot deploy a
/// package: use Package Manager in the Marketing Cloud UI.
#[derive(Debug)]
pub struct PackagesHandler<'a> {
    /// The owning client.
    client: &'a MarketingCloudClient,

    /// Optional per-call business unit override.
    account_id: Option<String>,
}

impl<'a> PackagesHandler<'a> {
    /// Creates a new handler bound to `client`.
    pub(crate) const fn new(client: &'a MarketingCloudClient) -> Self {
        Self {
            client,
            account_id: None,
        }
    }

    /// Scopes subsequent calls to a specific business unit (MID).
    #[must_use]
    pub fn for_business_unit(mut self, account_id: impl Into<String>) -> Self {
        self.account_id = Some(account_id.into());
        self
    }

    /// Starts building a package.
    ///
    /// `POST packaging/v1/packaging/jobs`
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or is rejected by Marketing Cloud.
    pub async fn create_job(
        &self,
        request: &PackagingJobRequest,
    ) -> Result<CreatePackagingJobResponse> {
        let body = serde_json::to_value(request)?;
        self.client
            .request_typed(Method::POST, JOBS, self.account_id.as_deref(), Some(&body))
            .await
    }

    /// Lists one page of packaging jobs.
    ///
    /// `GET packaging/v1/packaging/jobs`
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or is rejected by Marketing Cloud.
    pub async fn list_jobs(&self, query: &PackagingJobQuery) -> Result<Paged<PackagingJob>> {
        self.client
            .request_typed(Method::GET, &query.path(), self.account_id.as_deref(), None)
            .await
    }

    /// Retrieves a packaging job.
    ///
    /// `GET packaging/v1/packaging/jobs/{id}`
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or is rejected by Marketing Cloud.
    pub async fn get_job(&self, id: i64) -> Result<PackagingJob> {
        let path = format!("{JOBS}/{id}");
        self.client
            .request_typed(Method::GET, &path, self.account_id.as_deref(), None)
            .await
    }

    /// Downloads a completed package as JSON, the form that Package Manager
    /// deploys.
    ///
    /// `GET packaging/v1/packaging/jobs/{id}/package`
    ///
    /// # Errors
    ///
    /// Marketing Cloud answers 404 until the job is complete and 410 once the
    /// package has expired.
    pub async fn download(&self, id: i64) -> Result<serde_json::Value> {
        let path = format!("{JOBS}/{id}/package");
        self.client
            .request_raw(Method::GET, &path, self.account_id.as_deref(), None)
            .await
    }
}
