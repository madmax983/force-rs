//! Sends a plan and reports on every row.

use super::undo::UndoLog;
use super::{LoadPlan, RowPlan};
use crate::api::bulk::JobOperation;
use crate::api::bulk::sender::{Batch, Sender};
use crate::api::save::RowOutcome;
use crate::auth::Authenticator;
use crate::error::{ForceError, Result};

/// What a [`LoadPlan`] did, row by row.
#[derive(Debug, Clone)]
#[must_use = "a load can fail for some rows; check `failed`"]
pub struct LoadReport {
    object: String,
    rows: Vec<RowPlan>,
    outcomes: Vec<RowOutcome>,
}

impl LoadReport {
    /// The outcome of each input row, in input order.
    #[must_use]
    pub fn outcomes(&self) -> &[RowOutcome] {
        &self.outcomes
    }

    /// How many records were created.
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

    /// The rows that were sent, or were due to be, and are not known to be saved:
    /// their index in the input, and why.
    pub fn failed(&self) -> impl Iterator<Item = (usize, String)> {
        let problem = |(index, outcome): (usize, &RowOutcome)| Some((index, outcome.problem()?));
        self.outcomes.iter().enumerate().filter_map(problem)
    }

    /// What [`BulkHandler::undo_load`](crate::api::bulk::BulkHandler::undo_load) needs to undo this load. It implements
    /// `Serialize`, so you can save it and undo later.
    ///
    /// A record whose creation is [`RowOutcome::Unknown`] is not in it, because its
    /// ID is not known.
    pub fn undo_log(&self) -> UndoLog {
        let mut log = UndoLog::new(self.object.clone());
        for (row, outcome) in self.rows.iter().zip(&self.outcomes) {
            match (row, outcome) {
                (RowPlan::Create { values, .. }, RowOutcome::Created(id)) => {
                    log.created(id.clone(), values.clone());
                }
                // Undo compares with the org first, so an unknown update is safe.
                (
                    RowPlan::Update { id, changes },
                    RowOutcome::Updated(_) | RowOutcome::Unknown(_),
                ) => log.updated(id.clone(), changes.clone()),
                _ => {}
            }
        }
        log
    }
}

impl<A: Authenticator> LoadPlan<'_, A> {
    /// Sends the updates, then the creates, and reports on every row.
    ///
    /// If a job fails, later ones are not sent. The report still covers every row,
    /// so what was saved before a failure is not lost.
    ///
    /// # Errors
    ///
    /// Returns an error, and sends nothing, if there is a
    /// [`refusal`](Self::refusal).
    pub async fn apply(self) -> Result<LoadReport> {
        if let Some(reason) = self.refusal() {
            return Err(ForceError::InvalidInput(format!(
                "the {} load was not applied: {reason}",
                self.object
            )));
        }
        let mut updates = Batch::new(Some("Id"));
        let mut creates = Batch::new(Some(&self.key));
        for (index, row) in self.rows.iter().enumerate() {
            match row {
                RowPlan::Update { id, changes } => updates.push(
                    index,
                    Some(id.as_str()),
                    changes
                        .iter()
                        .map(|change| (change.field.as_str(), change.new.as_deref())),
                ),
                RowPlan::Create { key, values } => creates.push(
                    index,
                    Some(key),
                    values
                        .iter()
                        .map(|(field, value)| (field.as_str(), value.as_deref())),
                ),
                RowPlan::Unchanged { .. } | RowPlan::Invalid(_) => {}
            }
        }

        let mut outcomes: Vec<RowOutcome> = self
            .rows
            .iter()
            .map(|row| match row {
                RowPlan::Unchanged { id } => RowOutcome::Unchanged(id.clone()),
                RowPlan::Invalid(_) => RowOutcome::Invalid,
                RowPlan::Create { .. } | RowPlan::Update { .. } => {
                    RowOutcome::NotProcessed("not sent".to_string())
                }
            })
            .collect();
        let mut sender = Sender::new(self.handler, &self.object, self.options.poll_policy);
        for (index, sent) in sender.send(JobOperation::Update, updates).await {
            outcomes[index] = sent;
        }
        for (index, sent) in sender.send(JobOperation::Insert, creates).await {
            outcomes[index] = sent;
        }
        Ok(LoadReport {
            object: self.object,
            rows: self.rows,
            outcomes,
        })
    }
}
