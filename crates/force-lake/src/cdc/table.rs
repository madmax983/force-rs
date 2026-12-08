//! The change table: one row per record per batch, beside the snapshot table.
//!
//! It has every column of the snapshot table, all optional, plus:
//!
//! | Column | Type | Meaning |
//! |---|---|---|
//! | `_sf_batch` | `long` | Batch number, from 1. A `MERGE` reads one batch. |
//! | `_sf_op` | `string` | `U` (upsert) or `D` (delete). |
//! | `_sf_fields` | `string` | Columns the upsert sets, as `,Name,Phone,`. |
//! | `_sf_commit_ts` | `timestamptz` | Latest commit time of the folded events. |

use std::collections::BTreeSet;
use std::sync::Arc;

use iceberg::spec::{NestedField, PrimitiveType, Schema as IcebergSchema, Type};
use jiff::Timestamp;
use serde_json::{Map, Value};

use super::change::{ChangeOp, RecordChange};
use crate::error::{LakeError, Result};

/// Batch number column.
pub const BATCH_COLUMN: &str = "_sf_batch";
/// Operation column: `U` or `D`.
pub const OP_COLUMN: &str = "_sf_op";
/// Set-columns column: `,A,B,`.
pub const FIELDS_COLUMN: &str = "_sf_fields";
/// Commit timestamp column.
pub const COMMIT_TS_COLUMN: &str = "_sf_commit_ts";

/// Builds the change table schema from the snapshot table schema.
///
/// # Errors
///
/// Returns [`LakeError::Cdc`] if the snapshot schema already has a column
/// named like a change-table column, or [`LakeError::Iceberg`] if the schema
/// does not build.
pub fn changes_schema(base: &IcebergSchema) -> Result<IcebergSchema> {
    let mut fields = Vec::new();
    for field in base.as_struct().fields() {
        if field.name.starts_with("_sf_") {
            return Err(LakeError::cdc(format!(
                "snapshot column {} clashes with the change table's _sf_ columns",
                field.name
            )));
        }
        fields.push(Arc::new(NestedField::optional(
            field.id,
            field.name.clone(),
            (*field.field_type).clone(),
        )));
    }
    let next = base.highest_field_id();
    fields.push(Arc::new(NestedField::required(
        next + 1,
        BATCH_COLUMN,
        Type::Primitive(PrimitiveType::Long),
    )));
    fields.push(Arc::new(NestedField::required(
        next + 2,
        OP_COLUMN,
        Type::Primitive(PrimitiveType::String),
    )));
    fields.push(Arc::new(NestedField::optional(
        next + 3,
        FIELDS_COLUMN,
        Type::Primitive(PrimitiveType::String),
    )));
    fields.push(Arc::new(NestedField::optional(
        next + 4,
        COMMIT_TS_COLUMN,
        Type::Primitive(PrimitiveType::Timestamptz),
    )));
    Ok(IcebergSchema::builder().with_fields(fields).build()?)
}

/// The change-table row of one upsert or delete. A refetch must be resolved
/// first.
///
/// # Errors
///
/// Returns [`LakeError::Cdc`] for an unresolved refetch.
pub fn change_row(change: &RecordChange, batch: i64) -> Result<Value> {
    let mut row = Map::new();
    let op = match change.op {
        ChangeOp::Upsert => {
            for column in &change.set_columns {
                row.insert(
                    column.clone(),
                    change.values.get(column).cloned().unwrap_or(Value::Null),
                );
            }
            row.insert(
                FIELDS_COLUMN.to_owned(),
                Value::String(fields_list(&change.set_columns)),
            );
            "U"
        }
        ChangeOp::Delete => "D",
        ChangeOp::Refetch => {
            return Err(LakeError::cdc(format!(
                "record {} still needs a refetch",
                change.record_id
            )));
        }
    };
    row.insert("Id".to_owned(), Value::String(change.record_id.clone()));
    row.insert(BATCH_COLUMN.to_owned(), Value::from(batch));
    row.insert(OP_COLUMN.to_owned(), Value::String(op.to_owned()));
    let ts = Timestamp::from_millisecond(change.commit_timestamp)
        .map_or(Value::Null, |_| Value::from(change.commit_timestamp));
    row.insert(COMMIT_TS_COLUMN.to_owned(), ts);
    Ok(Value::Object(row))
}

/// `,A,B,`: each name between commas, so `strpos(fields, ',A,')` finds it.
#[must_use]
pub fn fields_list(columns: &BTreeSet<String>) -> String {
    let mut out = String::from(",");
    for column in columns {
        out.push_str(column);
        out.push(',');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_map::iceberg_schema_from_describe;
    use crate::test_fixtures::{describe_json, field_json};
    use serde_json::json;

    fn base() -> IcebergSchema {
        let describe = serde_json::from_value(describe_json(
            "Account",
            vec![
                field_json("Id", "id", json!({"nillable": false})),
                field_json("Name", "string", json!({"nillable": false})),
            ],
        ))
        .unwrap();
        iceberg_schema_from_describe(&describe).unwrap()
    }

    #[test]
    fn change_schema_makes_columns_optional_and_appends_meta_columns() {
        let base = base();
        let schema = changes_schema(&base).unwrap();
        let id = schema.field_by_name("Id").unwrap();
        assert!(!id.required);
        assert_eq!(id.id, base.field_by_name("Id").unwrap().id);
        let top = base.highest_field_id();
        for (offset, name, required) in [
            (1, BATCH_COLUMN, true),
            (2, OP_COLUMN, true),
            (3, FIELDS_COLUMN, false),
            (4, COMMIT_TS_COLUMN, false),
        ] {
            let field = schema.field_by_name(name).unwrap();
            assert_eq!(field.id, top + offset, "{name}");
            assert_eq!(field.required, required, "{name}");
        }
    }

    #[test]
    fn change_schema_rejects_a_clashing_column() {
        let schema = IcebergSchema::builder()
            .with_fields(vec![Arc::new(NestedField::optional(
                1,
                "_sf_op",
                Type::Primitive(PrimitiveType::String),
            ))])
            .build()
            .unwrap();
        let err = changes_schema(&schema).unwrap_err();
        assert!(err.to_string().contains("clashes"), "{err}");
    }

    fn change(op: ChangeOp) -> RecordChange {
        RecordChange {
            record_id: "001A".to_owned(),
            op,
            values: json!({"Id": "001A", "Name": "Acme", "Extra": 1})
                .as_object()
                .cloned()
                .unwrap(),
            set_columns: ["Id", "Name", "Phone"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            commit_timestamp: 1_712_693_965_000,
        }
    }

    #[test]
    fn upsert_row_carries_set_columns_and_meta() {
        let row = change_row(&change(ChangeOp::Upsert), 7).unwrap();
        assert_eq!(
            row,
            json!({
                "Id": "001A", "Name": "Acme", "Phone": null,
                "_sf_batch": 7, "_sf_op": "U", "_sf_fields": ",Id,Name,Phone,",
                "_sf_commit_ts": 1_712_693_965_000_i64
            })
        );
    }

    #[test]
    fn delete_row_has_only_the_key_and_meta() {
        let row = change_row(&change(ChangeOp::Delete), 2).unwrap();
        assert_eq!(
            row,
            json!({"Id": "001A", "_sf_batch": 2, "_sf_op": "D", "_sf_commit_ts": 1_712_693_965_000_i64})
        );
    }

    #[test]
    fn out_of_range_commit_time_is_null() {
        let mut c = change(ChangeOp::Delete);
        c.commit_timestamp = i64::MAX;
        assert_eq!(change_row(&c, 1).unwrap()["_sf_commit_ts"], Value::Null);
    }

    #[test]
    fn unresolved_refetch_is_an_error() {
        let err = change_row(&change(ChangeOp::Refetch), 1).unwrap_err();
        assert!(err.to_string().contains("refetch"), "{err}");
    }

    #[test]
    fn fields_list_wraps_names_in_commas() {
        assert_eq!(fields_list(&BTreeSet::new()), ",");
        let cols = ["A", "B"].into_iter().map(str::to_owned).collect();
        assert_eq!(fields_list(&cols), ",A,B,");
    }
}
