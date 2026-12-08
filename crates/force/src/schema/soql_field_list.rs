//! SOQL `SELECT` lists built from a describe.
//!
//! Use this to query every field of an object (SOQL has no `SELECT *` outside
//! `FIELDS(ALL)`, which is capped at 200 rows), or only the fields a later
//! insert or update can write back.
//!
//! ```
//! use force::schema::{FieldSelection, SoqlSelectOptions, generate_soql_select};
//! # use force::types::SObjectDescribe;
//! # fn demo(describe: &SObjectDescribe) {
//! let soql = generate_soql_select(describe, SoqlSelectOptions::new(FieldSelection::Updateable));
//! // "SELECT Id, Name, ... FROM Account"
//! # let _ = soql;
//! # }
//! ```

use crate::types::describe::{FieldDescribe, FieldType, SObjectDescribe};

/// Which fields of a describe go into the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FieldSelection {
    /// Every field the API accepts in a query.
    #[default]
    All,
    /// Fields an insert can set (`createable`). `Id` is left out.
    Createable,
    /// Fields an update can set (`updateable`), plus `Id` to key the update.
    Updateable,
}

/// Options for [`soql_field_names`] and [`generate_soql_select`].
///
/// The default selects [`FieldSelection::All`] and leaves out compound and
/// base64 fields, so the query also runs as a Bulk API 2.0 job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SoqlSelectOptions {
    /// Which fields to keep.
    pub selection: FieldSelection,
    /// Keep compound `address` and `location` fields. Their component fields
    /// (`BillingCity`, ...) are listed either way. Bulk API 2.0 rejects them.
    pub include_compound: bool,
    /// Keep `base64` (blob) fields. Bulk API 2.0 rejects them, and REST allows
    /// only one per query.
    pub include_base64: bool,
}

impl SoqlSelectOptions {
    /// Options for `selection`, with compound and base64 fields left out.
    #[must_use]
    pub const fn new(selection: FieldSelection) -> Self {
        Self {
            selection,
            include_compound: false,
            include_base64: false,
        }
    }

    /// Keeps compound `address` and `location` fields.
    #[must_use]
    pub const fn with_compound(mut self) -> Self {
        self.include_compound = true;
        self
    }

    /// Keeps `base64` fields.
    #[must_use]
    pub const fn with_base64(mut self) -> Self {
        self.include_base64 = true;
        self
    }

    pub(crate) fn keeps(self, field: &FieldDescribe) -> bool {
        if field.deprecated_and_hidden {
            return false;
        }
        match field.type_ {
            FieldType::Address | FieldType::Location if !self.include_compound => return false,
            FieldType::Base64 if !self.include_base64 => return false,
            _ => {}
        }
        match self.selection {
            FieldSelection::All => true,
            FieldSelection::Createable => field.createable,
            FieldSelection::Updateable => field.updateable || field.name == "Id",
        }
    }
}

/// Field API names selected by `options`, `Id` first, then sorted by name.
#[must_use]
pub fn soql_field_names(describe: &SObjectDescribe, options: SoqlSelectOptions) -> Vec<&str> {
    let mut names: Vec<&str> = describe
        .fields
        .iter()
        .filter(|f| options.keeps(f))
        .map(|f| f.name.as_str())
        .collect();
    names.sort_by(|a, b| crate::schema::cmp_field_names(a, b));
    names
}

/// A `SELECT <fields> FROM <object>` query for the fields selected by `options`.
///
/// Returns `SELECT Id FROM <object>` when no field matches, so the result is
/// always a valid query. Append `WHERE`/`LIMIT` clauses as needed.
#[must_use]
pub fn generate_soql_select(describe: &SObjectDescribe, options: SoqlSelectOptions) -> String {
    let names = soql_field_names(describe, options);
    let list = if names.is_empty() {
        "Id".to_string()
    } else {
        names.join(", ")
    };
    format!("SELECT {list} FROM {}", describe.name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::test_support::{describe, field, id_field};
    use crate::types::describe::FieldDescribe;

    fn account() -> SObjectDescribe {
        describe(
            "Account",
            vec![
                field("Name", FieldType::String),
                id_field(),
                FieldDescribe {
                    createable: false,
                    updateable: false,
                    ..field("CreatedDate", FieldType::Datetime)
                },
                FieldDescribe {
                    updateable: false,
                    ..field("Origin__c", FieldType::Picklist)
                },
                field("BillingAddress", FieldType::Address),
                field("BillingCity", FieldType::String),
                field("Logo__c", FieldType::Base64),
                FieldDescribe {
                    deprecated_and_hidden: true,
                    ..field("Old__c", FieldType::String)
                },
            ],
        )
    }

    #[test]
    fn all_is_bulk_safe_by_default() {
        assert_eq!(
            generate_soql_select(&account(), SoqlSelectOptions::default()),
            "SELECT Id, BillingCity, CreatedDate, Name, Origin__c FROM Account"
        );
    }

    #[test]
    fn createable_leaves_out_id_and_system_fields() {
        let options = SoqlSelectOptions::new(FieldSelection::Createable);
        assert_eq!(
            soql_field_names(&account(), options),
            ["BillingCity", "Name", "Origin__c"]
        );
    }

    #[test]
    fn updateable_keeps_id_for_the_update_key() {
        let options = SoqlSelectOptions::new(FieldSelection::Updateable);
        assert_eq!(
            soql_field_names(&account(), options),
            ["Id", "BillingCity", "Name"]
        );
    }

    #[test]
    fn compound_and_base64_are_opt_in() {
        let options = SoqlSelectOptions::default().with_compound().with_base64();
        let account = account();
        let names = soql_field_names(&account, options);
        assert!(names.contains(&"BillingAddress"));
        assert!(names.contains(&"Logo__c"));
        assert!(!names.contains(&"Old__c"));
    }

    #[test]
    fn empty_selection_still_yields_a_valid_query() {
        let d = describe("Thing__c", vec![id_field()]);
        assert_eq!(
            generate_soql_select(&d, SoqlSelectOptions::new(FieldSelection::Createable)),
            "SELECT Id FROM Thing__c"
        );
    }
}
