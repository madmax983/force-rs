//! Automation Studio API: automations by CustomerKey or id.

use crate::client::MarketingCloudClient;
use crate::error::{MarketingCloudError, Result};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::Method;
use serde::Deserialize;

/// Everything except the RFC 3986 unreserved characters.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Names an automation by its CustomerKey or by its object id.
///
/// Pass the plain value: it is percent-encoded into the URL for you.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AutomationRef {
    /// The CustomerKey (External Key in the UI), sent as `key:{key}`.
    Key(String),

    /// The object id (GUID).
    Id(String),
}

impl AutomationRef {
    /// Names an automation by CustomerKey.
    #[must_use]
    pub fn key(key: impl Into<String>) -> Self {
        Self::Key(key.into())
    }

    /// Names an automation by object id.
    #[must_use]
    pub fn id(id: impl Into<String>) -> Self {
        Self::Id(id.into())
    }

    /// The URL path segment for this reference.
    fn segment(&self) -> Result<String> {
        match self {
            Self::Key(key) if key.is_empty() => Err(MarketingCloudError::InvalidUrl(
                "the automation key is empty".to_string(),
            )),
            Self::Key(key) => Ok(format!("key:{}", utf8_percent_encode(key, SEGMENT))),
            // URL parsers resolve `.` and `..` even when they are percent-encoded.
            Self::Id(id) if matches!(id.as_str(), "" | "." | "..") => Err(
                MarketingCloudError::InvalidUrl(format!("{id:?} is not an automation id")),
            ),
            Self::Id(id) => Ok(utf8_percent_encode(id, SEGMENT).to_string()),
        }
    }
}

/// An automation definition.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct Automation {
    /// The object id (GUID).
    #[serde(default)]
    pub id: Option<String>,

    /// The CustomerKey.
    #[serde(default)]
    pub key: Option<String>,

    /// The display name.
    #[serde(default)]
    pub name: Option<String>,

    /// The description.
    #[serde(default)]
    pub description: Option<String>,

    /// The start source: 0 unspecified, 1 scheduled, 2 triggered, 3 chained,
    /// 4 Journey Builder event, 5 automation triggered.
    #[serde(rename = "typeId", default)]
    pub type_id: Option<i64>,

    /// The name of the start source (e.g. `"scheduled"`).
    #[serde(rename = "type", default)]
    pub automation_type: Option<String>,

    /// The numeric status.
    #[serde(rename = "statusId", default)]
    pub status_id: Option<i64>,

    /// The status (e.g. `"Ready"`, `"Running"`, `"PausedSchedule"`).
    #[serde(default)]
    pub status: Option<String>,

    /// The folder that holds the automation.
    #[serde(rename = "categoryId", default)]
    pub category_id: Option<i64>,

    /// When the automation last finished, as sent: it has no UTC offset.
    #[serde(rename = "lastRunTime", default)]
    pub last_run_time: Option<String>,

    /// The schedule, as sent.
    #[serde(default)]
    pub schedule: Option<serde_json::Value>,

    /// The steps, in order.
    #[serde(default)]
    pub steps: Vec<AutomationStep>,
}

/// One step of an [`Automation`].
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct AutomationStep {
    /// The step id.
    #[serde(default)]
    pub id: Option<String>,

    /// The step name.
    #[serde(default)]
    pub name: Option<String>,

    /// The position in the automation, from 1.
    #[serde(default)]
    pub step: Option<i64>,

    /// The activities that run in this step.
    #[serde(default)]
    pub activities: Vec<AutomationActivity>,
}

/// One activity of an [`AutomationStep`].
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct AutomationActivity {
    /// The id of this use of the activity.
    #[serde(default)]
    pub id: Option<String>,

    /// The activity name.
    #[serde(default)]
    pub name: Option<String>,

    /// The id of the activity itself.
    #[serde(rename = "activityObjectId", default)]
    pub activity_object_id: Option<String>,

    /// The kind of activity (e.g. 42 is an email send).
    #[serde(rename = "objectTypeId", default)]
    pub object_type_id: Option<i64>,

    /// The position in the step.
    #[serde(rename = "displayOrder", default)]
    pub display_order: Option<i64>,
}

/// Handler for the Automation Studio API.
///
/// Salesforce rolls out get, update, start and delete by CustomerKey from
/// January 19, 2027 (Spring '27). In December 2026 its API reference listed
/// only [`run_once`](Self::run_once) and
/// [`set_file_trigger_active`](Self::set_file_trigger_active) by key, and
/// [`get`](Self::get) by id. The other routes here follow the same
/// `key:{key}` pattern and are not confirmed against a live tenant.
#[derive(Debug)]
pub struct AutomationsHandler<'a> {
    /// The owning client.
    client: &'a MarketingCloudClient,

    /// Optional per-call business unit override.
    account_id: Option<String>,
}

impl<'a> AutomationsHandler<'a> {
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

    /// Retrieves an automation. Needs the `automations_read` scope.
    ///
    /// `GET automation/v1/automations/{id}` or `.../key:{key}`
    ///
    /// # Errors
    ///
    /// Returns an error if the reference is empty or the request fails.
    pub async fn get(&self, automation: &AutomationRef) -> Result<Automation> {
        let path = format!("automation/v1/automations/{}", automation.segment()?);
        self.client
            .request_typed(Method::GET, &path, self.account_id.as_deref(), None)
            .await
    }

    /// Changes the fields in `patch`. Needs the `automations_write` scope.
    ///
    /// The fields are those of the create request (`name`, `description`,
    /// `steps`, `startSource`, ...). Salesforce does not document the response,
    /// so it is not returned: call [`get`](Self::get) to read the result.
    ///
    /// `PATCH automation/v1/automations/{id}` or `.../key:{key}`
    ///
    /// # Errors
    ///
    /// Returns an error if the reference is empty or the request fails.
    pub async fn update(
        &self,
        automation: &AutomationRef,
        patch: &serde_json::Value,
    ) -> Result<()> {
        let path = format!("automation/v1/automations/{}", automation.segment()?);
        self.send(Method::PATCH, &path, Some(patch)).await
    }

    /// Deletes an automation. Needs the `automations_write` scope.
    ///
    /// `DELETE automation/v1/automations/{id}` or `.../key:{key}`
    ///
    /// # Errors
    ///
    /// Returns an error if the reference is empty or the request fails.
    pub async fn delete(&self, automation: &AutomationRef) -> Result<()> {
        let path = format!("automation/v1/automations/{}", automation.segment()?);
        self.send(Method::DELETE, &path, None).await
    }

    /// Starts one run of every activity in the automation. Needs the
    /// `automations_write` and `automations_execute` scopes.
    ///
    /// It returns when the run starts, not when it finishes. Marketing Cloud
    /// answers 400 if the automation is already running.
    ///
    /// `POST automation/v1/automations/{id}/actions/runallonce` or
    /// `.../key:{key}/actions/runallonce`
    ///
    /// # Errors
    ///
    /// Returns an error if the reference is empty or the request fails.
    pub async fn run_once(&self, automation: &AutomationRef) -> Result<()> {
        let path = format!(
            "automation/v1/automations/{}/actions/runallonce",
            automation.segment()?
        );
        self.send(Method::POST, &path, None).await
    }

    /// Activates or deactivates the file trigger of a file drop automation.
    /// Needs the `automations_write` and `automations_execute` scopes.
    ///
    /// `PATCH automation/v1/automations/filetrigger/{id}` or
    /// `.../filetrigger/key:{key}`
    ///
    /// # Errors
    ///
    /// Returns an error if the reference is empty or the request fails.
    pub async fn set_file_trigger_active(
        &self,
        automation: &AutomationRef,
        active: bool,
    ) -> Result<()> {
        let path = format!(
            "automation/v1/automations/filetrigger/{}",
            automation.segment()?
        );
        let body = serde_json::json!({ "isActive": active });
        self.send(Method::PATCH, &path, Some(&body)).await
    }

    /// Sends a request whose success body carries nothing.
    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<()> {
        self.client
            .request_bytes(method, path, self.account_id.as_deref(), body)
            .await
            .map(drop)
    }
}
