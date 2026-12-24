//! Puts a load back the way it was.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::FieldChange;
use super::cell::same;
use super::org::{self, Record};
use crate::api::bulk::sender::{Batch, NULL_CELL, Sender};
use crate::api::bulk::{BulkHandler, BulkPollPolicy, JobOperation};
use crate::api::save::RowOutcome;
use crate::auth::Authenticator;
use crate::error::{ForceError, Result};
use crate::types::SalesforceId;
use crate::types::describe::{FieldDescribe, FieldType};

/// What a load changed, so that [`BulkHandler::undo_load`] can undo it.
///
/// It holds record values, so store it as carefully as the records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoLog {
    object: String,
    updated: Vec<UpdatedRecord>,
    created: Vec<CreatedRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct UpdatedRecord {
    id: SalesforceId,
    changes: Vec<FieldChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CreatedRecord {
    id: SalesforceId,
    values: BTreeMap<String, Option<String>>,
}

impl UndoLog {
    pub(super) const fn new(object: String) -> Self {
        Self {
            object,
            updated: Vec::new(),
            created: Vec::new(),
        }
    }

    pub(super) fn updated(&mut self, id: SalesforceId, changes: Vec<FieldChange>) {
        self.updated.push(UpdatedRecord { id, changes });
    }

    pub(super) fn created(&mut self, id: SalesforceId, values: BTreeMap<String, Option<String>>) {
        self.created.push(CreatedRecord { id, values });
    }

    /// Whether there is nothing to undo.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.updated.is_empty() && self.created.is_empty()
    }
}

/// What an undo did to one record.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UndoOutcome {
    /// The old values are back.
    Restored,
    /// The created record was deleted.
    Deleted,
    /// The record already has its old values.
    AlreadyRestored,
    /// The record no longer exists.
    RecordGone,
    /// These fields changed after the load, so the record was left alone.
    ChangedSince(Vec<String>),
    /// Salesforce refused. The text is its message.
    Failed(String),
    /// Not done, because a job stopped.
    NotProcessed(String),
    /// Salesforce did not say what happened. Undo again to see.
    Unknown(String),
}

impl<A: Authenticator> BulkHandler<A> {
    /// Undoes a load: restores the updated records, then deletes the created ones.
    ///
    /// It first reads the records. One whose loaded fields changed after the load
    /// is left alone, as [`UndoOutcome::ChangedSince`]. Edits to other fields are
    /// not noticed, so a created record is deleted with them. Undo does not reverse
    /// what triggers and flows did.
    ///
    /// # Errors
    ///
    /// Returns an error, and changes nothing, if the records cannot be read.
    pub async fn undo_load(&self, log: &UndoLog) -> Result<Vec<(SalesforceId, UndoOutcome)>> {
        self.undo_load_with_policy(log, BulkPollPolicy::default())
            .await
    }

    /// [`undo_load`](Self::undo_load) with a limit on how long to wait for each job.
    ///
    /// # Errors
    ///
    /// The same as [`undo_load`](Self::undo_load).
    pub async fn undo_load_with_policy(
        &self,
        log: &UndoLog,
        policy: BulkPollPolicy,
    ) -> Result<Vec<(SalesforceId, UndoOutcome)>> {
        if log.is_empty() {
            return Ok(Vec::new());
        }
        crate::types::validator::validate_sobject_name(&log.object)?;
        let describe = org::describe(self, &log.object).await?;
        let fields: HashMap<&str, &FieldDescribe> = describe
            .fields
            .iter()
            .map(|field| (field.name.as_str(), field))
            .collect();
        let find = |name: &str| {
            fields.get(name).copied().ok_or_else(|| {
                ForceError::InvalidInput(format!("{} has no field `{name}`", describe.name))
            })
        };

        let mut columns = BTreeMap::new();
        let updated = log.updated.iter().flat_map(|record| &record.changes);
        let created = log.created.iter().flat_map(|record| record.values.keys());
        for name in updated.map(|change| &change.field).chain(created) {
            let field = find(name)?;
            if field.type_ != FieldType::Id {
                columns.insert(name.as_str(), field);
            }
        }
        let columns: Vec<_> = columns.into_values().collect();
        let ids: Vec<SalesforceId> = log
            .updated
            .iter()
            .map(|record| &record.id)
            .chain(log.created.iter().map(|record| &record.id))
            .map(SalesforceId::to_18)
            .collect();
        let current = org::read(
            self,
            &describe.name,
            find("Id")?,
            ids.iter().map(SalesforceId::as_str),
            &columns,
            policy,
        )
        .await?;

        let mut outcomes = vec![UndoOutcome::RecordGone; ids.len()];
        let mut restores = Batch::new(Some("Id"));
        let mut deletes = Batch::new(Some("Id"));
        for (index, id) in ids.iter().enumerate() {
            let Some([record]) = current.get(id.as_str()).map(Vec::as_slice) else {
                continue;
            };
            if let Some(update) = log.updated.get(index) {
                match restore(&fields, record, &update.changes) {
                    Ok(cells) => restores.push(index, Some(id.as_str()), cells.into_iter()),
                    Err(outcome) => outcomes[index] = outcome,
                }
            } else if let Some(create) = log.created.get(index - log.updated.len()) {
                let changed: Vec<String> = create
                    .values
                    .iter()
                    .filter(|(name, value)| {
                        !same(
                            fields[name.as_str()],
                            value_of(record, name),
                            value.as_deref(),
                        )
                    })
                    .map(|(name, _)| name.clone())
                    .collect();
                if changed.is_empty() {
                    deletes.push(index, Some(id.as_str()), std::iter::empty());
                } else {
                    outcomes[index] = UndoOutcome::ChangedSince(changed);
                }
            }
        }

        let mut sender = Sender::new(self, &describe.name, policy);
        for (operation, batch, done) in [
            (JobOperation::Update, restores, UndoOutcome::Restored),
            (JobOperation::Delete, deletes, UndoOutcome::Deleted),
        ] {
            for (index, sent) in sender.send(operation, batch).await {
                outcomes[index] = match sent {
                    RowOutcome::Failed(error) => UndoOutcome::Failed(error.to_string()),
                    RowOutcome::NotProcessed(why) => UndoOutcome::NotProcessed(why),
                    RowOutcome::Unknown(why) => UndoOutcome::Unknown(why),
                    _ => done.clone(),
                };
            }
        }
        Ok(ids.into_iter().zip(outcomes).collect())
    }
}

fn value_of<'r>(record: &'r Record, name: &str) -> Option<&'r str> {
    record.values.get(name).map(String::as_str)
}

/// A field's name and the value to write. `None` clears it.
type Cell<'l> = (&'l str, Option<&'l str>);

/// The cells that restore a record, or why it is left alone.
fn restore<'l>(
    fields: &HashMap<&str, &FieldDescribe>,
    record: &Record,
    changes: &'l [FieldChange],
) -> std::result::Result<Vec<Cell<'l>>, UndoOutcome> {
    let mut cells = Vec::new();
    let mut edited = Vec::new();
    for change in changes {
        let field = fields[change.field.as_str()];
        let now = value_of(record, &change.field);
        if same(field, now, change.old.as_deref()) {
            continue;
        }
        if !same(field, now, change.new.as_deref()) {
            edited.push(change.field.clone());
        }
        if change.old.as_deref() == Some(NULL_CELL) {
            return Err(UndoOutcome::Failed(format!(
                "{}: the old value is `{NULL_CELL}`, which Salesforce would read as a \
                 request to clear the field",
                change.field
            )));
        }
        cells.push((change.field.as_str(), change.old.as_deref()));
    }
    if !edited.is_empty() {
        Err(UndoOutcome::ChangedSince(edited))
    } else if cells.is_empty() {
        Err(UndoOutcome::AlreadyRestored)
    } else {
        Ok(cells)
    }
}
