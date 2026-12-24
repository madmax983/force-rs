//! [`Save`]: picks the API for the number of records and retries locked rows.

use std::collections::HashMap;
use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};

use super::collections::{self, Operation};
use super::{RowOutcome, SaveReport};
use crate::api::SObject;
use crate::api::bulk::sender::{Batch, NULL_CELL, Sender};
use crate::api::bulk::{BulkHandler, BulkPollPolicy, JobOperation, canonical_number};
use crate::api::sobject::{WritableField, to_object, writable};
use crate::auth::Authenticator;
use crate::error::{ForceError, Result};
use crate::types::SalesforceId;
use crate::types::validator::validate_external_id_field;

/// Salesforce recommends Bulk API 2.0 for more records than this.
const BULK_ABOVE: usize = 2_000;

const LOCKED: &str = "UNABLE_TO_LOCK_ROW";

/// A save that is ready to run. Await it. See
/// [`ForceClient::save`](crate::client::ForceClient::save).
#[derive(Debug)]
#[must_use = "a save sends nothing until you await it"]
pub struct Save<'r, T, A: Authenticator> {
    handler: BulkHandler<A>,
    records: &'r [T],
    upsert_by: Option<String>,
    clear: Vec<String>,
    options: Options,
}

#[derive(Debug, Clone, Copy)]
struct Options {
    bulk_above: usize,
    poll_policy: BulkPollPolicy,
    lock_retries: u32,
    lock_delay: Duration,
}

impl<'r, T, A: Authenticator> Save<'r, T, A> {
    pub(crate) fn new(handler: BulkHandler<A>, records: &'r [T]) -> Self {
        Self {
            handler,
            records,
            upsert_by: None,
            clear: Vec::new(),
            options: Options {
                bulk_above: BULK_ABOVE,
                poll_policy: BulkPollPolicy::default(),
                lock_retries: 3,
                lock_delay: Duration::from_secs(1),
            },
        }
    }

    /// Matches records by this external ID field, and creates those that match none.
    ///
    /// The struct must be able to write the field. The record's `Id` is not used.
    pub fn upsert_by(mut self, field: impl Into<String>) -> Self {
        self.upsert_by = Some(field.into());
        self
    }

    /// Fields to clear in the org when a record has them as `None`.
    ///
    /// For every other field, `None` means "leave it alone".
    pub fn clear_when_null<I, S>(mut self, fields: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.clear.extend(fields.into_iter().map(Into::into));
        self
    }

    /// Uses Bulk API 2.0 for more records than this. The default is 2,000.
    ///
    /// Updates and creates are counted apart.
    pub fn bulk_above(mut self, records: usize) -> Self {
        self.options.bulk_above = records;
        self
    }

    /// How long to wait for each Bulk job.
    pub fn poll_policy(mut self, policy: BulkPollPolicy) -> Self {
        self.options.poll_policy = policy;
        self
    }

    /// How often to send a record again when another process has locked a row that it
    /// needs, and how long to wait first. The wait doubles each time. The default is
    /// 3 times, after 1 second.
    pub fn lock_retries(mut self, times: u32, delay: Duration) -> Self {
        self.options.lock_retries = times;
        self.options.lock_delay = delay;
        self
    }
}

impl<'r, T, A> IntoFuture for Save<'r, T, A>
where
    T: SObject + Serialize + Sync,
    A: Authenticator + 'r,
{
    type Output = Result<SaveReport<'r, T>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'r>>;

    /// Sends the updates, then the creates.
    ///
    /// If a request or job does not complete, later ones are not sent. The report still
    /// covers every record, so what was saved before is not lost.
    ///
    /// # Errors
    ///
    /// Returns an error, and sends nothing, if a field name in
    /// [`upsert_by`](Save::upsert_by) or [`clear_when_null`](Save::clear_when_null)
    /// cannot be used, or if a record does not serialize to a JSON object. A record that
    /// Salesforce refuses is not an error: see [`SaveReport::failed`].
    fn into_future(self) -> Self::IntoFuture {
        let prepared = prepare(self.records, self.upsert_by.as_deref(), &self.clear);
        Box::pin(async move {
            let Prepared {
                mut outcomes,
                keyed,
                creates,
            } = prepared?;
            let keyed_operation = match &self.upsert_by {
                Some(field) => Operation::Upsert(field),
                None => Operation::Update,
            };
            let mut lanes = Lanes {
                handler: &self.handler,
                object: T::NAME,
                options: self.options,
                stopped: None,
            };
            lanes.save(keyed_operation, keyed, &mut outcomes).await;
            lanes.save(Operation::Create, creates, &mut outcomes).await;
            Ok(SaveReport::new(self.records, outcomes))
        })
    }
}

/// A record to send.
#[derive(Debug, Clone)]
struct Row {
    index: usize,
    /// The `Id` or external ID.
    key: Option<Value>,
    /// `Null` clears the field.
    values: Vec<(WritableField, Value)>,
}

struct Prepared {
    /// `NotProcessed` for a row that is still to be sent.
    outcomes: Vec<RowOutcome>,
    /// Updates, or upserts.
    keyed: Vec<Row>,
    creates: Vec<Row>,
}

/// Reads the records. No network access.
fn prepare<T: SObject + Serialize>(
    records: &[T],
    upsert_by: Option<&str>,
    clear: &[String],
) -> Result<Prepared> {
    crate::types::validator::validate_sobject_name(T::NAME)?;
    let fields = writable::<T>(|_| true);
    let find = |name: &str| {
        fields
            .iter()
            .find(|field| field.link().is_none() && field.name() == name)
            .ok_or_else(|| {
                ForceError::InvalidInput(format!(
                    "`{name}` is not a field that this {} struct can write",
                    T::NAME
                ))
            })
    };
    let key_field = upsert_by.map(find).transpose()?;
    if let Some(field) = key_field {
        validate_external_id_field(field.name())?;
    }
    for name in clear {
        let field = find(name)?;
        if field.is_create_only() || Some(field.name()) == upsert_by {
            return Err(ForceError::InvalidInput(format!(
                "`{name}` cannot be cleared"
            )));
        }
    }

    let mut prepared = Prepared {
        outcomes: vec![RowOutcome::NotProcessed("not sent".to_string()); records.len()],
        keyed: Vec::new(),
        creates: Vec::new(),
    };
    for (index, record) in records.iter().enumerate() {
        let mut object = to_object(record, T::NAME)?;
        let key = match key_field {
            Some(field) => {
                let key = object.remove(field.key()).filter(|key| !is_blank(key));
                if key.is_none() {
                    let why = format!("the record has no `{}`", field.name());
                    prepared.outcomes[index] = RowOutcome::NotProcessed(why);
                    continue;
                }
                key
            }
            None => match take_id(&mut object) {
                Ok(id) => id.map(|id| Value::from(id.as_str())),
                Err(why) => {
                    prepared.outcomes[index] = RowOutcome::NotProcessed(why);
                    continue;
                }
            },
        };
        let update = key.is_some() && key_field.is_none();
        let mut values = Vec::new();
        for field in &fields {
            if update && field.is_create_only() {
                continue;
            }
            match object.remove(field.key()) {
                Some(value) if !value.is_null() => values.push((*field, value)),
                _ if key.is_some() && clear.iter().any(|name| name == field.name()) => {
                    values.push((*field, Value::Null));
                }
                _ => {}
            }
        }
        let row = Row { index, key, values };
        match (&row.key, update) {
            // There is nothing to change.
            (Some(Value::String(id)), true) if row.values.is_empty() => {
                prepared.outcomes[index] = RowOutcome::Unchanged(SalesforceId::new(id)?);
            }
            (Some(_), _) => prepared.keyed.push(row),
            (None, _) => prepared.creates.push(row),
        }
    }
    refuse_repeated_keys(&mut prepared);
    Ok(prepared)
}

/// Two rows for one record have no safe order, so neither is sent.
fn refuse_repeated_keys(prepared: &mut Prepared) {
    let text = |row: &Row| row.key.as_ref().map(|key| plain(key).trim().to_string());
    let mut uses: HashMap<Option<String>, usize> = HashMap::new();
    for row in &prepared.keyed {
        *uses.entry(text(row)).or_default() += 1;
    }
    let outcomes = &mut prepared.outcomes;
    prepared.keyed.retain(|row| {
        let unique = uses[&text(row)] == 1;
        if !unique {
            outcomes[row.index] =
                RowOutcome::NotProcessed("another record in this save has the same key".into());
        }
        unique
    });
}

/// Removes the record's ID. `None` if it has none, or a blank one.
pub fn take_id(
    object: &mut Map<String, Value>,
) -> std::result::Result<Option<SalesforceId>, String> {
    let name = object.keys().find(|key| key.eq_ignore_ascii_case("id"));
    let Some(id) = name.cloned().and_then(|name| object.remove(&name)) else {
        return Ok(None);
    };
    if is_blank(&id) {
        return Ok(None);
    }
    SalesforceId::new(plain(&id))
        .map(|id| Some(id.to_18()))
        .map_err(|error| error.to_string())
}

fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        _ => false,
    }
}

/// A value without the quotes that JSON puts around text.
fn plain(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_string)
}

/// The two ways to send rows.
struct Lanes<'a, A: Authenticator> {
    handler: &'a BulkHandler<A>,
    object: &'a str,
    options: Options,
    /// Why nothing more is sent.
    stopped: Option<String>,
}

impl<A: Authenticator> Lanes<'_, A> {
    async fn save(
        &mut self,
        operation: Operation<'_>,
        rows: Vec<Row>,
        outcomes: &mut [RowOutcome],
    ) {
        let mut pending = rows;
        let mut delay = self.options.lock_delay;
        for attempt in 0..=self.options.lock_retries {
            if attempt > 0 {
                tokio::time::sleep(delay).await;
                delay = delay.saturating_mul(2);
            }
            if pending.len() > self.options.bulk_above {
                self.bulk(operation, &pending, outcomes).await;
            } else {
                self.collections(operation, &pending, outcomes).await;
            }
            // Salesforce saved nothing of a row that it could not lock.
            pending.retain(|row| {
                matches!(&outcomes[row.index], RowOutcome::Failed(error) if error.error_code == LOCKED)
            });
            if pending.is_empty() || self.stopped.is_some() {
                break;
            }
        }
    }

    async fn collections(
        &mut self,
        operation: Operation<'_>,
        rows: &[Row],
        outcomes: &mut [RowOutcome],
    ) {
        let records = rows
            .iter()
            .map(|row| {
                let mut record = Map::new();
                for (field, value) in &row.values {
                    field.insert(&mut record, value.clone());
                }
                if let Some(key) = &row.key {
                    let name = match operation {
                        Operation::Upsert(field) => field,
                        Operation::Create | Operation::Update => "id",
                    };
                    record.insert(name.to_string(), key.clone());
                }
                record
            })
            .collect();
        let sent = collections::send(
            &self.handler.inner,
            self.object,
            operation,
            records,
            &mut self.stopped,
        )
        .await;
        for (row, outcome) in rows.iter().zip(sent) {
            outcomes[row.index] = outcome;
        }
    }

    async fn bulk(&mut self, operation: Operation<'_>, rows: &[Row], outcomes: &mut [RowOutcome]) {
        let (job, key) = match operation {
            Operation::Create => (JobOperation::Insert, None),
            Operation::Update => (JobOperation::Update, Some("Id")),
            Operation::Upsert(field) => (JobOperation::Upsert, Some(field)),
        };
        let mut cells = Vec::with_capacity(rows.len());
        for row in rows {
            match RowCells::new(row, operation == Operation::Create) {
                Ok(row_cells) => cells.push((row.index, row_cells)),
                Err(why) => outcomes[row.index] = RowOutcome::NotProcessed(why),
            }
        }
        let mut batch = Batch::new(key);
        for (index, row) in &cells {
            let values = row
                .values
                .iter()
                .map(|(column, value)| (*column, value.as_deref()));
            batch.push(*index, row.key.as_deref(), values);
        }
        let mut sender = Sender::new(self.handler, self.object, self.options.poll_policy);
        sender.stopped.clone_from(&self.stopped);
        for (index, outcome) in sender.send(job, batch).await {
            outcomes[index] = outcome;
        }
        self.stopped = sender.stopped;
    }
}

/// A row as Bulk CSV text.
struct RowCells {
    key: Option<String>,
    /// Column names and values. `None` clears the field.
    values: Vec<(&'static str, Option<String>)>,
}

impl RowCells {
    /// # Errors
    ///
    /// Returns why a CSV file cannot hold a value.
    fn new(row: &Row, create: bool) -> std::result::Result<Self, String> {
        let mut values = Vec::with_capacity(row.values.len());
        for (field, value) in &row.values {
            let cell = cell(field.name(), value)?;
            // A new record has nothing to clear.
            if cell.is_some() || !create {
                values.push((field.name(), cell));
            }
        }
        let key = row.key.as_ref().map(|key| cell("the key", key));
        Ok(Self {
            key: key.transpose()?.flatten(),
            values,
        })
    }
}

/// The CSV text for `value`. `None` is a blank field, as empty text is in REST.
pub fn cell(name: &str, value: &Value) -> std::result::Result<Option<String>, String> {
    match value {
        _ if is_blank(value) => Ok(None),
        Value::String(text) if text.trim() == NULL_CELL => Err(format!(
            "{name}: Salesforce would read `{NULL_CELL}` as a request to clear the field"
        )),
        Value::Number(number) => {
            let text = number.to_string();
            Ok(Some(canonical_number(&text).unwrap_or(text)))
        }
        Value::String(_) | Value::Bool(_) => Ok(Some(plain(value))),
        _ => Err(format!(
            "{name}: a Bulk save cannot write a list or an object"
        )),
    }
}
