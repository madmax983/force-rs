//! Load plans: see what a bulk load would change before it runs, send only the
//! changed rows, and undo it.

mod apply;
mod cell;
mod decide;
mod org;
mod undo;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{BulkHandler, BulkPollPolicy};
use crate::api::SObject;
use crate::api::sobject::WritableField;
use crate::auth::Authenticator;
use crate::error::{ForceError, Result, SerializationError};
use crate::types::SalesforceId;
use decide::Fields;

pub use apply::LoadReport;
pub use undo::{UndoLog, UndoOutcome};

/// The field that matches an input row to a record in the org.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadKey(String);

impl LoadKey {
    /// Match by record ID. Every row must exist, so nothing is created.
    #[must_use]
    pub fn id() -> Self {
        Self("Id".to_string())
    }

    /// Match by an external ID field. A row that matches no record is created.
    #[must_use]
    pub fn external_id(field: impl Into<String>) -> Self {
        Self(field.into())
    }
}

/// Why a row cannot be loaded.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RowProblem {
    /// The row has no value for the key field.
    #[error("the key is empty")]
    MissingKey,
    /// Another input row has the same key.
    #[error("another row has the same key")]
    RepeatedKey,
    /// The key matches more than one record.
    #[error("the key matches {0} records")]
    AmbiguousKey(usize),
    /// No record has this ID.
    #[error("no record has this ID")]
    RecordNotFound,
    /// The object has no such field, or you cannot see it.
    #[error("{0}: no such field")]
    UnknownField(String),
    /// The row names the field twice, with different upper and lower case.
    #[error("{0}: given twice")]
    RepeatedField(String),
    /// The field cannot be set on a new record.
    #[error("{0}: cannot be set on a new record")]
    NotCreateable(String),
    /// The value differs from the org's, and the field cannot be updated.
    #[error("{0}: cannot be updated")]
    NotUpdateable(String),
    /// Bulk API 2.0 cannot load this type of field.
    #[error("{0}: Bulk API 2.0 cannot load this type of field")]
    UnsupportedField(String),
    /// A new record needs a value here.
    #[error("{0}: required on a new record")]
    Required(String),
    /// The field cannot be blank.
    #[error("{0}: cannot be cleared")]
    CannotClear(String),
    /// The value does not match the field's type.
    #[error("{field}: expected {expected}")]
    WrongValue {
        /// The field.
        field: String,
        /// What the field takes.
        expected: &'static str,
    },
    /// The text is longer than the field.
    #[error("{field}: {length} characters, and the limit is {max}")]
    TooLong {
        /// The field.
        field: String,
        /// Characters in the value.
        length: usize,
        /// Characters that fit.
        max: usize,
    },
    /// A restricted picklist does not have this value.
    #[error("{field}: `{value}` is not in the picklist")]
    NotInPicklist {
        /// The field.
        field: String,
        /// The value.
        value: String,
    },
    /// The value is `#N/A`, which Bulk API 2.0 reads as "clear this field".
    #[error("{0}: Salesforce would read `#N/A` as a request to clear the field")]
    ReservedText(String),
}

/// One field that an update changes. `None` is a blank field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldChange {
    /// The field's API name.
    pub field: String,
    /// The value in the org.
    pub old: Option<String>,
    /// The value to write.
    pub new: Option<String>,
}

/// What a [`LoadPlan`] does with one input row.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RowPlan {
    /// No record matches, so one is created with these values.
    Create {
        /// The key value.
        key: String,
        /// Field names and values. `None` keeps a field blank that has a default.
        values: BTreeMap<String, Option<String>>,
    },
    /// The record exists and differs.
    Update {
        /// The record.
        id: SalesforceId,
        /// The fields that differ. Only these are sent.
        changes: Vec<FieldChange>,
    },
    /// The record already has these values. Nothing is sent.
    Unchanged {
        /// The record.
        id: SalesforceId,
    },
    /// The row cannot be loaded.
    Invalid(Vec<RowProblem>),
}

/// Configures a [`LoadPlan`]. See [`BulkHandler::load_plan`].
#[derive(Debug)]
#[must_use = "call `compare` to build the plan"]
pub struct LoadPlanBuilder<'a, A: Authenticator> {
    handler: &'a BulkHandler<A>,
    object: String,
    key: LoadKey,
    clear: Vec<String>,
    options: Options,
}

#[derive(Debug, Clone, Copy, Default)]
struct Options {
    max_creates: Option<usize>,
    max_updates: Option<usize>,
    skip_invalid: bool,
    poll_policy: BulkPollPolicy,
}

impl<A: Authenticator> BulkHandler<A> {
    /// Starts a plan that loads rows into `object`, matched to its records by `key`.
    ///
    /// Nothing is written until [`LoadPlan::apply`].
    ///
    /// ```no_run
    /// # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> force::error::Result<()> {
    /// use force::api::bulk::LoadKey;
    /// use serde_json::json;
    ///
    /// let rows = [
    ///     json!({ "Erp_Id__c": "A-1", "Name": "Acme", "Rating": "Hot" }),
    ///     json!({ "Erp_Id__c": "A-2", "Name": "Globex", "Rating": null }),
    /// ];
    /// let bulk = client.bulk();
    /// let plan = bulk
    ///     .load_plan("Account", LoadKey::external_id("Erp_Id__c"))
    ///     .max_updates(500)
    ///     .compare(&rows)
    ///     .await?;
    /// println!("{plan}");
    ///
    /// let report = plan.apply().await?;
    /// for (row, message) in report.failed() {
    ///     eprintln!("row {row}: {message}");
    /// }
    /// // Changed your mind?
    /// bulk.undo_load(&report.undo_log()).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn load_plan(&self, object: impl Into<String>, key: LoadKey) -> LoadPlanBuilder<'_, A> {
        LoadPlanBuilder {
            handler: self,
            object: object.into(),
            key,
            clear: Vec::new(),
            options: Options::default(),
        }
    }
}

impl<'a, A: Authenticator> LoadPlanBuilder<'a, A> {
    /// Fields to clear in the org when a row has them as `null` or blank text.
    ///
    /// For every other field, `null` means "leave it alone".
    pub fn clear_when_null<I, S>(mut self, fields: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.clear.extend(fields.into_iter().map(Into::into));
        self
    }

    /// Refuses to apply a plan that creates more records than this.
    pub fn max_creates(mut self, limit: usize) -> Self {
        self.options.max_creates = Some(limit);
        self
    }

    /// Refuses to apply a plan that updates more records than this.
    pub fn max_updates(mut self, limit: usize) -> Self {
        self.options.max_updates = Some(limit);
        self
    }

    /// Applies the valid rows when others are invalid. The default is to apply none.
    pub fn skip_invalid(mut self) -> Self {
        self.options.skip_invalid = true;
        self
    }

    /// How long to wait for each Bulk job.
    pub fn poll_policy(mut self, policy: BulkPollPolicy) -> Self {
        self.options.poll_policy = policy;
        self
    }

    /// Checks `rows` against the object's describe and compares them with the org.
    ///
    /// A row is anything that serializes to a flat JSON object of field names and
    /// values. Its records are read with Bulk queries, one for a few thousand rows.
    ///
    /// # Errors
    ///
    /// Returns an error if a row is not an object, if the key or a
    /// [`clear_when_null`](Self::clear_when_null) field cannot be used, or if a
    /// request fails. A row with bad values is not an error: it is
    /// [`RowPlan::Invalid`].
    pub async fn compare<T: Serialize + Sync>(self, rows: &[T]) -> Result<LoadPlan<'a, A>> {
        let rows = rows.iter().map(to_map).collect::<Result<Vec<_>>>()?;
        self.compare_maps(rows, &[]).await
    }

    /// [`compare`](Self::compare) for structs that derive [`SObject`].
    ///
    /// Only the fields the struct may write are loaded, so parents, children and
    /// `read_only` fields are left out. `create_only` fields are
    /// loaded for new records only.
    ///
    /// # Errors
    ///
    /// The same as [`compare`](Self::compare), and if `T` is another object than
    /// the plan's.
    pub async fn compare_records<T: SObject + Serialize + Sync>(
        self,
        records: &[T],
    ) -> Result<LoadPlan<'a, A>> {
        if !T::NAME.eq_ignore_ascii_case(&self.object) {
            return Err(ForceError::InvalidInput(format!(
                "the plan loads {}, and the records are {}",
                self.object,
                T::NAME
            )));
        }
        let mut writable = Vec::new();
        T::push_writable(&mut writable);
        let rows = records
            .iter()
            .map(|record| {
                let mut values = to_map(record)?;
                let mut row = Map::new();
                // `Id` is not writable, but it can be the key.
                if self.key.0.eq_ignore_ascii_case("id")
                    && let Some(value) = values.remove(T::id_key().unwrap_or("Id"))
                {
                    row.insert("Id".to_string(), value);
                }
                for field in &writable {
                    if field.link().is_some()
                        && values.get(field.key()).is_some_and(|v| !v.is_null())
                    {
                        return Err(ForceError::InvalidInput(format!(
                            "a load plan cannot link by external ID (`{}`); use the parent's \
                             record ID, or `ForceClient::save`",
                            field.name()
                        )));
                    }
                    let clears = || {
                        let name = |clear: &String| clear.eq_ignore_ascii_case(field.name());
                        self.clear.iter().any(name).then_some(Value::Null)
                    };
                    // `skip_serializing_if` leaves out a `None` that should clear.
                    if let Some(value) = values.remove(field.key()).or_else(clears) {
                        row.insert(field.name().to_string(), value);
                    }
                }
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        let create_only: Vec<_> = writable
            .iter()
            .filter(|field| field.is_create_only())
            .map(WritableField::name)
            .collect();
        self.compare_maps(rows, &create_only).await
    }

    async fn compare_maps(
        self,
        rows: Vec<Map<String, Value>>,
        create_only: &[&str],
    ) -> Result<LoadPlan<'a, A>> {
        crate::types::validator::validate_sobject_name(&self.object)?;
        let describe = org::describe(self.handler, &self.object).await?;
        let fields = Fields::new(&describe, &self.key, &self.clear, create_only)?;
        let rows: Vec<_> = rows.into_iter().map(|row| fields.read(row)).collect();

        let columns = fields.columns(&rows);
        let keys = rows.iter().filter_map(|row| row.key.as_deref());
        let current = org::read(
            self.handler,
            &describe.name,
            fields.key(),
            keys,
            &columns,
            self.options.poll_policy,
        )
        .await?;

        Ok(LoadPlan {
            handler: self.handler,
            rows: fields.decide(rows, &current),
            key: fields.key().name.clone(),
            object: describe.name,
            options: self.options,
        })
    }
}

fn to_map<T: Serialize>(row: &T) -> Result<Map<String, Value>> {
    match serde_json::to_value(row).map_err(SerializationError::from)? {
        Value::Object(map) => Ok(map),
        _ => Err(ForceError::InvalidInput(
            "a row must serialize to a JSON object".to_string(),
        )),
    }
}

/// What a load would do, row by row. Print it to review it, then [`apply`](Self::apply) it.
///
/// A plan checks what describe knows. Validation rules, triggers, flows and
/// duplicate rules run in the org, so a planned row can still fail. The org can
/// also change between the plan and `apply`.
#[derive(Debug)]
#[must_use = "a plan writes nothing until `apply`"]
pub struct LoadPlan<'a, A: Authenticator> {
    handler: &'a BulkHandler<A>,
    object: String,
    key: String,
    rows: Vec<RowPlan>,
    options: Options,
}

impl<A: Authenticator> LoadPlan<'_, A> {
    /// The plan for each input row, in input order.
    #[must_use]
    pub fn rows(&self) -> &[RowPlan] {
        &self.rows
    }

    /// How many records the plan creates.
    #[must_use]
    pub fn creates(&self) -> usize {
        self.count(|row| matches!(row, RowPlan::Create { .. }))
    }

    /// How many records the plan updates.
    #[must_use]
    pub fn updates(&self) -> usize {
        self.count(|row| matches!(row, RowPlan::Update { .. }))
    }

    /// How many records already have the row's values.
    #[must_use]
    pub fn unchanged(&self) -> usize {
        self.count(|row| matches!(row, RowPlan::Unchanged { .. }))
    }

    /// The rows that cannot be loaded, by index in the input.
    pub fn invalid(&self) -> impl Iterator<Item = (usize, &[RowProblem])> {
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| match row {
                RowPlan::Invalid(problems) => Some((index, problems.as_slice())),
                _ => None,
            })
    }

    fn count(&self, keep: impl Fn(&RowPlan) -> bool) -> usize {
        self.rows.iter().filter(|row| keep(row)).count()
    }

    /// Why [`apply`](Self::apply) would refuse this plan, if it would.
    #[must_use]
    pub fn refusal(&self) -> Option<String> {
        let invalid = self.invalid().count();
        if invalid > 0 && !self.options.skip_invalid {
            return Some(format!(
                "{invalid} invalid row(s); fix them, or call `skip_invalid` to load the rest"
            ));
        }
        for (what, count, limit) in [
            ("create", self.creates(), self.options.max_creates),
            ("update", self.updates(), self.options.max_updates),
        ] {
            if let Some(limit) = limit
                && count > limit
            {
                return Some(format!(
                    "it would {what} {count} records; the limit is {limit}"
                ));
            }
        }
        None
    }
}

/// The counts, then the first rows that change or are invalid.
impl<A: Authenticator> fmt::Display for LoadPlan<'_, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const SHOWN: usize = 20;

        write!(
            f,
            "{}: {} to create, {} to update, {} unchanged, {} invalid",
            self.object,
            self.creates(),
            self.updates(),
            self.unchanged(),
            self.invalid().count()
        )?;
        let notable = || {
            self.rows
                .iter()
                .enumerate()
                .filter(|(_, row)| !matches!(row, RowPlan::Unchanged { .. }))
        };
        for (index, row) in notable().take(SHOWN) {
            match row {
                RowPlan::Create { key, .. } => write!(f, "\n  + row {index}: {}={key}", self.key)?,
                RowPlan::Update { id, changes } => {
                    write!(f, "\n  ~ row {index}: {id}")?;
                    for change in changes {
                        write!(
                            f,
                            "\n      {}: {} -> {}",
                            change.field,
                            Shown(change.old.as_deref()),
                            Shown(change.new.as_deref())
                        )?;
                    }
                }
                RowPlan::Invalid(problems) => {
                    write!(f, "\n  ! row {index}")?;
                    for problem in problems {
                        write!(f, "\n      {problem}")?;
                    }
                }
                RowPlan::Unchanged { .. } => {}
            }
        }
        let hidden = notable().count().saturating_sub(SHOWN);
        if hidden > 0 {
            write!(f, "\n  ... and {hidden} more")?;
        }
        if let Some(reason) = self.refusal() {
            write!(f, "\nCannot be applied: {reason}")?;
        }
        Ok(())
    }
}

/// A cell on one line, cut to a readable length.
struct Shown<'a>(Option<&'a str>);

impl fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const LENGTH: usize = 60;

        let Some(text) = self.0 else {
            return f.write_str("(blank)");
        };
        let start: String = text.chars().take(LENGTH).collect();
        write!(f, "{start:?}")?;
        if start.len() < text.len() {
            f.write_str("...")?;
        }
        Ok(())
    }
}
