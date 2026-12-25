//! Turns input rows and current org values into a plan. No network access.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{Map, Value};

use super::cell::{canonical, check_cell, same, to_cell};
use super::org::{Current, Record};
use super::{FieldChange, LoadKey, RowPlan, RowProblem};
use crate::error::{ForceError, Result};
use crate::types::SalesforceId;
use crate::types::describe::{FieldDescribe, FieldType, SObjectDescribe};

/// An object's fields, looked up by name in any letter case.
pub(super) struct Fields<'a> {
    by_name: HashMap<String, &'a FieldDescribe>,
    describe: &'a SObjectDescribe,
    key: &'a FieldDescribe,
    clear: HashSet<&'a str>,
    /// Fields that an update leaves alone.
    create_only: HashSet<&'a str>,
}

/// An input row whose values were read as their field types.
pub(super) struct InputRow<'a> {
    pub(super) key: Option<String>,
    /// The value of each field, or why it cannot be read. `None` clears the field.
    values: Vec<(
        &'a FieldDescribe,
        std::result::Result<Option<String>, RowProblem>,
    )>,
    /// Problems that stop the row whether or not a field is sent.
    problems: Vec<RowProblem>,
}

impl<'a> Fields<'a> {
    pub(super) fn new(
        describe: &'a SObjectDescribe,
        key: &LoadKey,
        clear: &[String],
        create_only: &[&str],
    ) -> Result<Self> {
        let by_name: HashMap<_, _> = describe
            .fields
            .iter()
            .map(|field| (field.name.to_ascii_lowercase(), field))
            .collect();
        let find = |name: &str| {
            by_name
                .get(&name.to_ascii_lowercase())
                .copied()
                .ok_or_else(|| {
                    ForceError::InvalidInput(format!("{} has no field `{name}`", describe.name))
                })
        };
        let key = find(&key.0)?;
        if key.type_ != FieldType::Id && !(key.external_id && key.filterable) {
            return Err(ForceError::InvalidInput(format!(
                "`{}` is not an external ID field, so it cannot match rows to records",
                key.name
            )));
        }
        let clear = clear
            .iter()
            .map(|name| find(name).map(|field| field.name.as_str()))
            .collect::<Result<HashSet<_>>>()?;
        let create_only = create_only
            .iter()
            // An unknown field is a problem of each row that has it.
            .filter_map(|name| by_name.get(&name.to_ascii_lowercase()))
            .map(|field| field.name.as_str())
            .collect();
        if clear.contains(key.name.as_str()) {
            return Err(ForceError::InvalidInput(format!(
                "`{}` is the key, so it cannot be cleared",
                key.name
            )));
        }
        Ok(Self {
            by_name,
            describe,
            key,
            clear,
            create_only,
        })
    }

    pub(super) const fn key(&self) -> &'a FieldDescribe {
        self.key
    }

    pub(super) fn read(&self, row: Map<String, Value>) -> InputRow<'a> {
        let mut read = InputRow {
            key: None,
            values: Vec::new(),
            problems: Vec::new(),
        };
        let mut seen = HashSet::new();
        for (name, value) in row {
            let Some(field) = self.by_name.get(&name.to_ascii_lowercase()).copied() else {
                read.problems.push(RowProblem::UnknownField(name));
                continue;
            };
            if !seen.insert(&field.name) {
                read.problems
                    .push(RowProblem::RepeatedField(field.name.clone()));
                continue;
            }
            let clears = self.clear.contains(field.name.as_str());
            if value.is_null() && !clears {
                continue;
            }
            let cell = if is_loadable(field) {
                to_cell(field, &value)
            } else {
                Err(RowProblem::UnsupportedField(field.name.clone()))
            };
            if field.name == self.key.name
                && let Ok(Some(key)) = &cell
            {
                read.key = key_form(field, key);
            }
            // Blank text means the same as null.
            if clears || !matches!(cell, Ok(None)) {
                read.values.push((field, cell));
            }
        }
        if read.key.is_none() {
            read.problems.push(RowProblem::MissingKey);
        }
        read
    }

    /// The fields to read from the org, without `Id` and the key. A field with no
    /// readable value is left out: Bulk API 2.0 refuses to query some of them.
    pub(super) fn columns(&self, rows: &[InputRow<'a>]) -> Vec<&'a FieldDescribe> {
        let used: BTreeSet<&str> = rows
            .iter()
            .flat_map(|row| &row.values)
            .filter(|(_, cell)| cell.is_ok())
            .map(|(field, _)| field.name.as_str())
            .collect();
        self.describe
            .fields
            .iter()
            .filter(|field| used.contains(field.name.as_str()))
            .filter(|field| field.name != self.key.name && field.type_ != FieldType::Id)
            .collect()
    }

    /// Plans each row. `current` holds the records that match the rows' keys.
    pub(super) fn decide(&self, rows: Vec<InputRow<'a>>, current: &Current) -> Vec<RowPlan> {
        let mut uses: HashMap<String, usize> = HashMap::new();
        for key in rows.iter().filter_map(|row| row.key.as_ref()) {
            *uses.entry(key.clone()).or_default() += 1;
        }
        rows.into_iter()
            .map(|mut row| {
                let key = row.key.take();
                let mut problems = std::mem::take(&mut row.problems);
                if key.as_ref().is_some_and(|key| uses[key] > 1) {
                    problems.push(RowProblem::RepeatedKey);
                }
                let matches = key
                    .as_ref()
                    .and_then(|key| current.get(key))
                    .map_or(&[][..], Vec::as_slice);
                let plan = match matches {
                    [] if key.is_none() => {
                        problems.extend(row.values.into_iter().filter_map(|(_, cell)| cell.err()));
                        None
                    }
                    [] if self.key.type_ == FieldType::Id => {
                        problems.push(RowProblem::RecordNotFound);
                        None
                    }
                    [] => Some(self.create(row, &mut problems)),
                    [record] => Some(self.update(row, record, &mut problems)),
                    several => {
                        problems.push(RowProblem::AmbiguousKey(several.len()));
                        None
                    }
                };
                match plan {
                    Some(plan) if problems.is_empty() => plan,
                    _ => RowPlan::Invalid(problems),
                }
            })
            .collect()
    }

    fn create(&self, row: InputRow<'a>, problems: &mut Vec<RowProblem>) -> RowPlan {
        let mut values = BTreeMap::new();
        for (field, value) in row.values {
            let value = match value {
                Ok(value) => value,
                Err(problem) => {
                    problems.push(problem);
                    continue;
                }
            };
            if !field.createable {
                // A field that cannot be set needs no clearing.
                if value.is_none() {
                    continue;
                }
                problems.push(RowProblem::NotCreateable(field.name.clone()));
            } else if let Err(problem) = check_cell(field, value.as_deref()) {
                problems.push(problem);
            }
            values.insert(field.name.clone(), value);
        }
        for field in &self.describe.fields {
            // Salesforce sets a missing checkbox to false.
            if field.createable
                && !field.nillable
                && !field.defaulted_on_create
                && field.type_ != FieldType::Boolean
                && !values.contains_key(&field.name)
                // The value is there, but wrong, and already reported.
                && !problems.iter().any(|problem| names(problem, &field.name))
            {
                problems.push(RowProblem::Required(field.name.clone()));
            }
        }
        RowPlan::Create {
            key: values
                .get(&self.key.name)
                .cloned()
                .flatten()
                .unwrap_or_default(),
            values,
        }
    }

    fn update(
        &self,
        row: InputRow<'a>,
        record: &Record,
        problems: &mut Vec<RowProblem>,
    ) -> RowPlan {
        let mut changes = Vec::new();
        for (field, new) in row.values {
            if self.create_only.contains(field.name.as_str()) {
                continue;
            }
            let new = match new {
                Ok(new) => new,
                Err(problem) => {
                    problems.push(problem);
                    continue;
                }
            };
            let old = if field.type_ == FieldType::Id {
                Some(record.id.as_str())
            } else {
                record.values.get(&field.name).map(String::as_str)
            };
            if same(field, old, new.as_deref()) {
                continue;
            }
            if !field.updateable {
                problems.push(RowProblem::NotUpdateable(field.name.clone()));
            } else if let Err(problem) = check_cell(field, new.as_deref()) {
                problems.push(problem);
            }
            changes.push(FieldChange {
                field: field.name.clone(),
                old: old.map(str::to_string),
                new,
            });
        }
        let id: SalesforceId = record.id.clone();
        if changes.is_empty() {
            RowPlan::Unchanged { id }
        } else {
            RowPlan::Update { id, changes }
        }
    }
}

fn names(problem: &RowProblem, name: &str) -> bool {
    match problem {
        RowProblem::WrongValue { field, .. }
        | RowProblem::RepeatedField(field)
        | RowProblem::UnsupportedField(field) => field == name,
        _ => false,
    }
}

/// The form in which equal keys are equal strings.
pub(super) fn key_form(field: &FieldDescribe, text: &str) -> Option<String> {
    let text = canonical(&field.type_, text)?;
    // Record IDs are case-sensitive, whatever describe says.
    let any_case = !field.case_sensitive && field.type_ != FieldType::Id;
    Some(if any_case { text.to_lowercase() } else { text })
}

/// Bulk API 2.0 CSV holds neither compound nor binary values.
const fn is_loadable(field: &FieldDescribe) -> bool {
    !matches!(
        field.type_,
        FieldType::Address | FieldType::Location | FieldType::Base64
    )
}
