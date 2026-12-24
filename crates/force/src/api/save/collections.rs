//! Sends rows through sObject Collections: up to 200 records in each request.

use reqwest::Method;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::RowOutcome;
use crate::auth::Authenticator;
use crate::error::{ApiError, ForceError, HttpError, Result};
use crate::session::Session;
use crate::types::SalesforceId;

/// Most records in one request.
pub(super) const MAX_RECORDS: usize = 200;

/// How the records of a request reach the org.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation<'a> {
    Create,
    Update,
    /// By this external ID field.
    Upsert(&'a str),
}

#[derive(Deserialize)]
struct SaveResult {
    #[serde(default)]
    id: Option<SalesforceId>,
    success: bool,
    /// Only upserts have it.
    #[serde(default)]
    created: bool,
    #[serde(default)]
    errors: Vec<ApiError>,
}

impl SaveResult {
    fn into_outcome(self, operation: Operation<'_>) -> RowOutcome {
        match (self.success, self.id) {
            (true, Some(id)) => {
                let id = id.to_18();
                if operation == Operation::Create || self.created {
                    RowOutcome::Created(id)
                } else {
                    RowOutcome::Updated(id)
                }
            }
            (true, None) => {
                RowOutcome::Unknown("Salesforce reported success without a record ID".to_string())
            }
            (false, _) => RowOutcome::Failed(self.errors.into_iter().next().unwrap_or_else(|| {
                ApiError::new("Salesforce refused the record without a reason", "UNKNOWN")
            })),
        }
    }
}

/// Sends `records` and returns the outcome of each one, in order.
///
/// After a request that does not complete, `stopped` holds the reason and nothing
/// more is sent.
pub(super) async fn send<A: Authenticator>(
    session: &Session<A>,
    object: &str,
    operation: Operation<'_>,
    records: Vec<Map<String, Value>>,
    stopped: &mut Option<String>,
) -> Vec<RowOutcome> {
    let mut outcomes = Vec::with_capacity(records.len());
    let mut records = records.into_iter().peekable();
    while records.peek().is_some() {
        let chunk: Vec<_> = records.by_ref().take(MAX_RECORDS).collect();
        let count = chunk.len();
        if let Some(why) = stopped {
            let why = format!("an earlier request did not complete: {why}");
            outcomes.extend(vec![RowOutcome::NotProcessed(why); count]);
            continue;
        }
        let outcome = match send_chunk(session, object, operation, chunk).await {
            Ok(results) if results.len() == count => {
                outcomes.extend(results.into_iter().map(|r| r.into_outcome(operation)));
                continue;
            }
            Ok(results) => RowOutcome::Unknown(format!(
                "Salesforce returned {} results for {count} records",
                results.len()
            )),
            Err(error) if may_have_run(&error) => RowOutcome::Unknown(error.to_string()),
            Err(error) => RowOutcome::NotProcessed(error.to_string()),
        };
        *stopped = outcome.problem();
        outcomes.extend(vec![outcome; count]);
    }
    outcomes
}

async fn send_chunk<A: Authenticator>(
    session: &Session<A>,
    object: &str,
    operation: Operation<'_>,
    records: Vec<Map<String, Value>>,
) -> Result<Vec<SaveResult>> {
    let (method, path) = match operation {
        Operation::Create => (Method::POST, "composite/sobjects".to_string()),
        Operation::Update => (Method::PATCH, "composite/sobjects".to_string()),
        Operation::Upsert(field) => (
            Method::PATCH,
            format!("composite/sobjects/{object}/{field}"),
        ),
    };
    let records: Vec<_> = records
        .into_iter()
        .map(|mut record| {
            record.insert("attributes".to_string(), json!({ "type": object }));
            record
        })
        .collect();
    let url = session.resolve_url(&path).await?;
    let request = session
        .request(method, &url)
        .json(&json!({ "allOrNone": false, "records": records }))
        .build()
        .map_err(HttpError::from)?;
    session
        .send_request_and_decode(request, "Saving records failed")
        .await
}

/// Whether the records of a request that ended with `error` may be saved.
pub(super) fn may_have_run(error: &ForceError) -> bool {
    match error {
        ForceError::Http(error) => match error {
            HttpError::StatusError { status_code, .. } => *status_code >= 500,
            HttpError::RequestFailed(error) => !(error.is_connect() || error.is_builder()),
            HttpError::Timeout { .. } | HttpError::PayloadTooLarge { .. } => true,
            HttpError::RateLimitExceeded { .. }
            | HttpError::InvalidUrl(_)
            | HttpError::RequestBuildError(_)
            | HttpError::ApiVersionRetired { .. } => false,
        },
        // The answer to a request that ran could not be read.
        ForceError::Serialization(_) | ForceError::Io(_) => true,
        _ => false,
    }
}
