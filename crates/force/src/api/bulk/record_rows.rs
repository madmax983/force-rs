//! CSV rows for a stream of [`SObject`] structs, with the same columns in every row.

use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};

use super::JobOperation;
use crate::api::SObject;
use crate::api::save::{cell, take_id};
use crate::api::sobject::{WritableField, to_object, writable};
use crate::error::{ForceError, Result};

/// Which columns a job for one struct has.
#[derive(Debug)]
pub struct Columns {
    object: &'static str,
    id_key: Option<&'static str>,
    key: Option<Key>,
    fields: Vec<WritableField>,
}

#[derive(Debug, Clone, Copy)]
enum Key {
    Id,
    External(WritableField),
}

impl Columns {
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] if `T` cannot write the external ID field,
    /// or has no field for the operation to write.
    pub fn new<T: SObject>(operation: JobOperation, external_id: Option<&str>) -> Result<Self> {
        let mut fields = writable::<T>(|_| true);
        let key = match (operation, external_id) {
            (JobOperation::Insert | JobOperation::Refresh, _) => None,
            (JobOperation::Upsert, Some(name)) if !name.eq_ignore_ascii_case("id") => {
                let position = fields
                    .iter()
                    .position(|field| field.link().is_none() && field.name() == name);
                let Some(position) = position else {
                    return Err(ForceError::InvalidInput(format!(
                        "`{name}` is not a field that this {} struct can write",
                        T::NAME
                    )));
                };
                Some(Key::External(fields.remove(position)))
            }
            _ => Some(Key::Id),
        };
        match operation {
            JobOperation::Update => fields.retain(|field| !field.is_create_only()),
            JobOperation::Delete | JobOperation::HardDelete => fields.clear(),
            _ => {}
        }
        let deletes = matches!(operation, JobOperation::Delete | JobOperation::HardDelete);
        if fields.is_empty() && !deletes {
            return Err(ForceError::InvalidInput(format!(
                "this {} struct has no field to write",
                T::NAME
            )));
        }
        Ok(Self {
            object: T::NAME,
            id_key: T::id_key(),
            key,
            fields,
        })
    }

    /// # Errors
    ///
    /// Returns an error if the record is not a JSON object, or if a CSV file cannot hold
    /// a value of it.
    pub fn row<T: Serialize>(&self, record: &T) -> Result<Row> {
        let mut object = to_object(record, self.object)?;
        let mut cells = Vec::with_capacity(self.fields.len() + 1);
        match self.key {
            None => {}
            Some(Key::Id) => {
                let id = take_id(&mut object, self.id_key).map_err(ForceError::InvalidInput)?;
                cells.push(("Id", id.map_or_else(String::new, |id| id.to_string())));
            }
            Some(Key::External(field)) => cells.push(column(&mut object, field)?),
        }
        for field in &self.fields {
            cells.push(column(&mut object, *field)?);
        }
        Ok(Row(cells))
    }
}

fn column(
    object: &mut serde_json::Map<String, serde_json::Value>,
    field: WritableField,
) -> Result<(&'static str, String)> {
    let value = object.remove(field.key()).unwrap_or_default();
    let text = cell(field.name(), &value).map_err(ForceError::InvalidInput)?;
    Ok((field.name(), text.unwrap_or_default()))
}

/// Column names and values.
#[derive(Debug)]
pub struct Row(Vec<(&'static str, String)>);

impl Serialize for Row {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut row = serializer.serialize_struct("Row", self.0.len())?;
        for (name, value) in &self.0 {
            row.serialize_field(name, value)?;
        }
        row.end()
    }
}
