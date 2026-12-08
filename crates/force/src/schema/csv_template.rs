//! CSV import templates for Bulk API 2.0 ingest jobs.
//!
//! The header row lists the fields an insert (or update) can write, in the
//! same order as [`soql_field_names`](crate::schema::soql_field_names). Mock
//! rows are optional and use the same placeholders as
//! [`generate_mock_data`](crate::schema::generate_mock_data), plus the first
//! active value of each picklist. Lines end in LF, the Bulk API 2.0 default.

use crate::schema::mock_data_generator::mock_value;
use crate::schema::soql_field_list::{FieldSelection, SoqlSelectOptions};
use crate::types::describe::{FieldDescribe, FieldType, SObjectDescribe};
use serde_json::Value;

/// A CSV template for an ingest job: a header row, then `mock_rows` rows of
/// placeholder values.
///
/// Use [`FieldSelection::Createable`] for `insert`, [`FieldSelection::Updateable`]
/// for `update` (keeps `Id`). Compound and base64 fields are always left out
/// because Bulk API 2.0 cannot load them.
#[must_use]
pub fn generate_csv_template(
    describe: &SObjectDescribe,
    selection: FieldSelection,
    mock_rows: usize,
) -> String {
    let options = SoqlSelectOptions::new(selection);
    let mut fields: Vec<&FieldDescribe> = describe
        .fields
        .iter()
        .filter(|f| options.keeps(f))
        .collect();
    fields.sort_by(|a, b| crate::schema::cmp_field_names(&a.name, &b.name));

    let mut out = String::with_capacity(fields.len() * 16 * (mock_rows + 1));
    write_row(&mut out, fields.iter().map(|f| f.name.clone()));
    let row: Vec<String> = fields.iter().map(|f| mock_cell(f)).collect();
    for _ in 0..mock_rows {
        write_row(&mut out, row.iter().cloned());
    }
    out
}

fn mock_cell(field: &FieldDescribe) -> String {
    if matches!(field.type_, FieldType::Picklist | FieldType::Multipicklist)
        && let Some(value) = field
            .picklist_values
            .as_deref()
            .and_then(|values| values.iter().find(|v| v.active))
    {
        return value.value.clone();
    }
    match mock_value(field) {
        Value::Null => String::new(),
        Value::String(s) => s,
        other => other.to_string(),
    }
}

fn write_row(out: &mut String, cells: impl Iterator<Item = String>) {
    for (i, cell) in cells.enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_escaped(out, &cell);
    }
    out.push('\n');
}

/// RFC 4180 quoting: wrap in quotes when the cell holds a comma, quote or line break.
fn push_escaped(out: &mut String, cell: &str) {
    if cell.contains([',', '"', '\n', '\r']) {
        out.push('"');
        out.push_str(&cell.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(cell);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::test_support::{describe, field, id_field, reference};
    use crate::types::describe::PicklistValue;

    fn picklist_value(value: &str, active: bool) -> PicklistValue {
        PicklistValue {
            active,
            default_value: false,
            label: value.to_string(),
            valid_for: None,
            value: value.to_string(),
        }
    }

    fn contact() -> SObjectDescribe {
        describe(
            "Contact",
            vec![
                id_field(),
                field("LastName", FieldType::String),
                reference("AccountId", "Account"),
                field("DoNotCall", FieldType::Boolean),
                FieldDescribe {
                    picklist_values: Some(vec![
                        picklist_value("Retired", false),
                        picklist_value("Web", true),
                    ]),
                    ..field("LeadSource", FieldType::Picklist)
                },
                field("MailingAddress", FieldType::Address),
                FieldDescribe {
                    updateable: false,
                    ..field("Legacy_Key__c", FieldType::String)
                },
            ],
        )
    }

    #[test]
    fn insert_template_has_header_only_by_default() {
        assert_eq!(
            generate_csv_template(&contact(), FieldSelection::Createable, 0),
            "AccountId,DoNotCall,LastName,LeadSource,Legacy_Key__c\n"
        );
    }

    #[test]
    fn mock_rows_use_placeholders_and_active_picklist_values() {
        let csv = generate_csv_template(&contact(), FieldSelection::Createable, 2);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[1],
            "001000000000000AAA,true,mock_string,Web,mock_string"
        );
        assert_eq!(lines[1], lines[2]);
    }

    #[test]
    fn update_template_keys_on_id() {
        let csv = generate_csv_template(&contact(), FieldSelection::Updateable, 0);
        assert_eq!(csv, "Id,AccountId,DoNotCall,LastName,LeadSource\n");
    }

    #[test]
    fn cells_with_separators_are_quoted() {
        let mut out = String::new();
        write_row(
            &mut out,
            ["plain", "a,b", "say \"hi\"", "two\nlines"]
                .into_iter()
                .map(String::from),
        );
        assert_eq!(out, "plain,\"a,b\",\"say \"\"hi\"\"\",\"two\nlines\"\n");
    }
}
