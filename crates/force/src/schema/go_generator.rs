//! Go struct generator.
//!
//! Emits one exported struct per describe with `encoding/json` tags that
//! match the Salesforce API names, so `json.Unmarshal` reads REST records
//! directly. Nillable fields are pointers with `omitempty`. Dates and datetimes
//! stay `string`: Salesforce datetimes (`+0000` offsets) don't parse as
//! `time.Time` RFC 3339.

use crate::types::describe::{FieldDescribe, FieldType, SObjectDescribe};
use std::collections::HashSet;
use std::fmt::Write;

/// Generates a Go struct for `describe`. The output has no `package` clause.
#[must_use]
pub fn generate_go_struct(describe: &SObjectDescribe) -> String {
    let mut out = String::with_capacity(describe.fields.len() * 64);
    write_go_struct(&mut out, describe);
    out
}

/// Writes a Go struct for `describe` to `out`.
pub fn write_go_struct(out: &mut String, describe: &SObjectDescribe) {
    let mut fields: Vec<&FieldDescribe> = describe.fields.iter().collect();
    fields.sort_by(|a, b| crate::schema::cmp_field_names(&a.name, &b.name));

    let type_name = go_identifier(&describe.name);
    let _ = writeln!(out, "// {type_name} is the {} SObject.", describe.label);
    let _ = writeln!(out, "type {type_name} struct {{");

    let mut used = HashSet::new();
    for field in fields {
        let ident = unique(&go_identifier(&field.name), &mut used);
        let base = go_type(&field.type_);
        // Maps and `any` are already nil-able; a pointer adds nothing.
        let (ty, omit) = if field.nillable && !base.starts_with("map") && base != "any" {
            (format!("*{base}"), ",omitempty")
        } else if field.nillable {
            (base.to_string(), ",omitempty")
        } else {
            (base.to_string(), "")
        };
        let _ = writeln!(out, "\t{ident} {ty} `json:\"{}{omit}\"`", field.name);
    }
    out.push_str("}\n");
}

fn go_type(ft: &FieldType) -> &'static str {
    match ft {
        FieldType::Boolean => "bool",
        FieldType::Int => "int64",
        FieldType::Double | FieldType::Currency | FieldType::Percent => "float64",
        FieldType::Address | FieldType::Location => "map[string]any",
        // History OldValue/NewValue: string, number or boolean depending on the field.
        FieldType::AnyType => "any",
        _ => "string",
    }
}

/// `My_Field__c` -> `MyFieldC`; a leading digit gets an `F` prefix.
fn go_identifier(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for word in name.split(|c: char| !c.is_ascii_alphanumeric()) {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, 'F');
    }
    out
}

/// Appends `2`, `3`, ... until `ident` is unused (`Foo__c` and `Foo_c` collide).
fn unique(ident: &str, used: &mut HashSet<String>) -> String {
    let mut candidate = ident.to_string();
    let mut n = 2;
    while !used.insert(candidate.clone()) {
        candidate = format!("{ident}{n}");
        n += 1;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::test_support::{describe, field, id_field, reference};

    #[test]
    fn generates_tagged_struct() {
        let d = describe(
            "Order_Line__c",
            vec![
                id_field(),
                FieldDescribe {
                    nillable: false,
                    ..field("IsDeleted", FieldType::Boolean)
                },
                field("Quantity__c", FieldType::Double),
                field("Units__c", FieldType::Int),
                reference("Account__c", "Account"),
                field("Ship_To__c", FieldType::Address),
                field("CreatedDate", FieldType::Datetime),
            ],
        );
        let expected = "// OrderLineC is the Order_Line__c SObject.\n\
type OrderLineC struct {\n\
\tId string `json:\"Id\"`\n\
\tAccountC *string `json:\"Account__c,omitempty\"`\n\
\tCreatedDate *string `json:\"CreatedDate,omitempty\"`\n\
\tIsDeleted bool `json:\"IsDeleted\"`\n\
\tQuantityC *float64 `json:\"Quantity__c,omitempty\"`\n\
\tShipToC map[string]any `json:\"Ship_To__c,omitempty\"`\n\
\tUnitsC *int64 `json:\"Units__c,omitempty\"`\n\
}\n";
        assert_eq!(generate_go_struct(&d), expected);
    }

    #[test]
    fn identifiers_are_exported_valid_and_unique() {
        assert_eq!(go_identifier("x2"), "X2");
        assert_eq!(go_identifier("3D_Model__c"), "F3DModelC");
        let d = describe(
            "A",
            vec![
                field("Foo__c", FieldType::String),
                field("Foo_c", FieldType::String),
            ],
        );
        let go = generate_go_struct(&d);
        assert!(go.contains("\tFooC *string `json:\"Foo__c,omitempty\"`"));
        assert!(go.contains("\tFooC2 *string `json:\"Foo_c,omitempty\"`"));
    }

    #[test]
    fn any_type_maps_to_go_any() {
        let d = describe(
            "AccountHistory",
            vec![field("NewValue", FieldType::AnyType)],
        );
        assert!(generate_go_struct(&d).contains("\tNewValue any `json:\"NewValue,omitempty\"`"));
    }
}
