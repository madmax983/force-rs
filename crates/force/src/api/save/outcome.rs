//! What happened to each record of a save.

use crate::error::{ApiError, ForceError, HttpError};
use crate::types::SalesforceId;

/// What happened to one input row.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RowOutcome {
    /// A record was created.
    Created(SalesforceId),
    /// The record was updated.
    Updated(SalesforceId),
    /// The record already had these values, so nothing was sent.
    Unchanged(SalesforceId),
    /// The plan found the row invalid, so nothing was sent.
    Invalid,
    /// Salesforce refused the row.
    Failed(ApiError),
    /// The row was not saved: it could not be sent, or its request or job, or an
    /// earlier one, stopped. The text says why.
    NotProcessed(String),
    /// Salesforce did not say what happened, for example because the connection
    /// failed. The row may be saved, so sending it again can create a duplicate.
    Unknown(String),
}

impl RowOutcome {
    /// The record, if it is saved.
    #[must_use]
    pub const fn id(&self) -> Option<&SalesforceId> {
        match self {
            Self::Created(id) | Self::Updated(id) | Self::Unchanged(id) => Some(id),
            _ => None,
        }
    }

    /// Why the row is not known to be saved: `None` if it is, or if a plan found it
    /// [`Invalid`](Self::Invalid).
    #[must_use]
    pub fn problem(&self) -> Option<String> {
        match self {
            Self::Failed(error) => Some(error.to_string()),
            Self::NotProcessed(why) | Self::Unknown(why) => Some(why.clone()),
            _ => None,
        }
    }
}

/// What a save did, record by record.
#[derive(Debug, Clone)]
#[must_use = "a save can fail for some records; check `failed`"]
pub struct SaveReport<'r, T> {
    records: &'r [T],
    outcomes: Vec<RowOutcome>,
    children: Vec<Vec<(String, SalesforceId)>>,
}

/// A record that is not known to be saved.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SaveFailure<'r, T> {
    /// The record's position in the input.
    pub index: usize,
    /// The record.
    pub record: &'r T,
    /// Why, in one line.
    pub message: String,
    /// The outcome, which tells a refused record from an unknown one.
    pub outcome: RowOutcome,
}

impl<'r, T> SaveReport<'r, T> {
    pub(crate) const fn new(records: &'r [T], outcomes: Vec<RowOutcome>) -> Self {
        Self {
            records,
            outcomes,
            children: Vec::new(),
        }
    }

    #[cfg(feature = "composite")]
    pub(crate) fn with_children(mut self, children: Vec<Vec<(String, SalesforceId)>>) -> Self {
        self.children = children;
        self
    }

    /// The outcome of each record, in input order.
    #[must_use]
    pub fn outcomes(&self) -> &[RowOutcome] {
        &self.outcomes
    }

    /// How many records were created. Child records are not counted.
    #[must_use]
    pub fn created(&self) -> usize {
        let created = |outcome: &&RowOutcome| matches!(outcome, RowOutcome::Created(_));
        self.outcomes.iter().filter(created).count()
    }

    /// How many records were updated.
    #[must_use]
    pub fn updated(&self) -> usize {
        let updated = |outcome: &&RowOutcome| matches!(outcome, RowOutcome::Updated(_));
        self.outcomes.iter().filter(updated).count()
    }

    /// The ID of the record at `index`, if it is saved.
    #[must_use]
    pub fn id(&self, index: usize) -> Option<&SalesforceId> {
        self.outcomes.get(index)?.id()
    }

    /// The IDs of the child records that were created with the record at `index`.
    ///
    /// Each comes with its path, such as `Contacts[0]` or `Cases[1].CaseComments[0]`.
    /// It is empty for a save without child records.
    #[must_use]
    pub fn child_ids(&self, index: usize) -> &[(String, SalesforceId)] {
        self.children.get(index).map_or(&[], Vec::as_slice)
    }

    /// Whether every record is saved.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.outcomes.iter().all(|outcome| outcome.id().is_some())
    }

    /// The records that are not known to be saved, and why.
    pub fn failed(&self) -> impl Iterator<Item = SaveFailure<'r, T>> {
        self.records
            .iter()
            .zip(&self.outcomes)
            .enumerate()
            .filter_map(|(index, (record, outcome))| {
                Some(SaveFailure {
                    index,
                    record,
                    message: outcome.problem()?,
                    outcome: outcome.clone(),
                })
            })
    }
}

/// Whether the records of a request that ended with `error` may be saved.
pub fn may_have_run(error: &ForceError) -> bool {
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
