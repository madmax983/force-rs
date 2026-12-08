//! SQL `INSERT` seed data, matching the tables from
//! [`generate_ddl`](crate::schema::generate_ddl).
//!
//! Feed it query results (`serde_json::Value` records) to fill a local mirror
//! of an object. [`generate_mock_data`](crate::schema::generate_mock_data)
//! output works too, but it has no `Id` (not createable) while `generate_ddl`
//! makes `Id` the primary key: set an `Id` on each mock row first.

use crate::types::describe::SObjectDescribe;
use serde_json::Value;
use std::fmt::Write;

/// One `INSERT INTO <object> (...) VALUES (...);` line per JSON object in `rows`.
///
/// Columns are the describe's fields (in [`generate_ddl`](crate::schema::generate_ddl)
/// order) that appear in at least one row. Keys not in the describe, such as
/// `attributes`, are ignored. A field missing from a row is `NULL`. Strings are
/// single-quoted with `'` doubled; nested objects are written as JSON text.
/// Rows that aren't JSON objects are skipped. Returns an empty string when no
/// column matches.
#[must_use]
pub fn generate_sql_inserts(describe: &SObjectDescribe, rows: &[Value]) -> String {
    let objects: Vec<&serde_json::Map<String, Value>> =
        rows.iter().filter_map(Value::as_object).collect();

    let mut columns: Vec<&str> = describe
        .fields
        .iter()
        .map(|f| f.name.as_str())
        .filter(|name| objects.iter().any(|row| row.contains_key(*name)))
        .collect();
    columns.sort_by(|a, b| crate::schema::cmp_field_names(a, b));
    if columns.is_empty() {
        return String::new();
    }

    let header = format!(
        "INSERT INTO {} ({}) VALUES (",
        describe.name,
        columns.join(", ")
    );
    let mut out = String::with_capacity(objects.len() * (header.len() + columns.len() * 16));
    for row in objects {
        out.push_str(&header);
        for (i, column) in columns.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write_literal(&mut out, row.get(*column).unwrap_or(&Value::Null));
        }
        out.push_str(");\n");
    }
    out
}

fn write_literal(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("NULL"),
        Value::Bool(true) => out.push_str("TRUE"),
        Value::Bool(false) => out.push_str("FALSE"),
        Value::Number(n) => {
            let _ = write!(out, "{n}");
        }
        Value::String(s) => push_quoted(out, s),
        nested => push_quoted(out, &nested.to_string()),
    }
}

fn push_quoted(out: &mut String, s: &str) {
    out.push('\'');
    out.push_str(&s.replace('\'', "''"));
    out.push('\'');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::generate_mock_data;
    use crate::schema::test_support::{describe, field, id_field};
    use crate::types::describe::FieldType;
    use serde_json::json;

    fn account() -> SObjectDescribe {
        describe(
            "Account",
            vec![
                field("Name", FieldType::String),
                id_field(),
                field("IsActive__c", FieldType::Boolean),
                field("Employees__c", FieldType::Int),
                field("BillingAddress", FieldType::Address),
            ],
        )
    }

    #[test]
    fn writes_one_insert_per_row() {
        let rows = vec![
            json!({"attributes": {"type": "Account"}, "Id": "001A", "Name": "O'Brien", "IsActive__c": false, "Employees__c": 12}),
            json!({"Id": "001B", "BillingAddress": {"city": "Paris"}}),
            json!("not a record"),
        ];
        assert_eq!(
            generate_sql_inserts(&account(), &rows),
            "INSERT INTO Account (Id, BillingAddress, Employees__c, IsActive__c, Name) VALUES ('001A', NULL, 12, FALSE, 'O''Brien');\n\
INSERT INTO Account (Id, BillingAddress, Employees__c, IsActive__c, Name) VALUES ('001B', '{\"city\":\"Paris\"}', NULL, NULL, NULL);\n"
        );
    }

    #[test]
    fn seeds_from_mock_data() {
        let mut row = generate_mock_data(&account());
        assert!(
            row.get("Id").is_none(),
            "mock data leaves out the primary key"
        );
        row["Id"] = json!("001000000000001AAA");
        let sql = generate_sql_inserts(&account(), &[row]);
        assert_eq!(
            sql,
            "INSERT INTO Account (Id, BillingAddress, Employees__c, IsActive__c, Name) VALUES ('001000000000001AAA', NULL, 42, TRUE, 'mock_string');\n"
        );
    }

    #[test]
    fn no_matching_columns_is_empty() {
        assert_eq!(generate_sql_inserts(&account(), &[json!({"Other": 1})]), "");
        assert_eq!(generate_sql_inserts(&account(), &[]), "");
    }
}
