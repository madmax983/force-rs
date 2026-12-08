//! PlantUML entity-relationship diagram generator.
//!
//! One `entity` per describe, `Id` above the divider, required (non-nillable)
//! fields marked `*`. A lookup draws an edge only when its target is in the
//! set; required lookups (master-detail and required lookups) use `||`,
//! optional ones `o|`. For a Mermaid diagram built from live describes, see
//! [`SchemaGraph`](crate::schema::SchemaGraph).

use crate::types::describe::{FieldDescribe, FieldType, SObjectDescribe};
use std::collections::HashSet;
use std::fmt::Write;

/// Generates a PlantUML ER diagram (`@startuml` .. `@enduml`) for `describes`.
#[must_use]
pub fn generate_plantuml(describes: &[SObjectDescribe]) -> String {
    let mut out = String::with_capacity(describes.len() * 1024);
    write_plantuml(&mut out, describes);
    out
}

/// Writes a PlantUML ER diagram for `describes` to `out`.
pub fn write_plantuml(out: &mut String, describes: &[SObjectDescribe]) {
    let mut objects: Vec<&SObjectDescribe> = describes.iter().collect();
    objects.sort_by(|a, b| a.name.cmp(&b.name));
    let names: HashSet<&str> = objects.iter().map(|d| d.name.as_str()).collect();

    out.push_str("@startuml\nhide circle\nskinparam linetype ortho\n");
    for object in &objects {
        write_entity(out, object);
    }

    let mut edges = Vec::new();
    for object in &objects {
        for field in &object.fields {
            if field.type_ != FieldType::Reference {
                continue;
            }
            let parent_end = if field.nillable { "o|" } else { "||" };
            for target in field
                .reference_to
                .iter()
                .filter(|t| names.contains(t.as_str()))
            {
                edges.push(format!(
                    "{} }}o--{parent_end} {} : {}",
                    object.name, target, field.name
                ));
            }
        }
    }
    edges.sort();
    if !edges.is_empty() {
        out.push('\n');
        for edge in edges {
            out.push_str(&edge);
            out.push('\n');
        }
    }
    out.push_str("@enduml\n");
}

fn write_entity(out: &mut String, describe: &SObjectDescribe) {
    let mut fields: Vec<&FieldDescribe> = describe.fields.iter().collect();
    fields.sort_by(|a, b| crate::schema::cmp_field_names(&a.name, &b.name));

    let label = describe.label.replace('"', "'");
    let _ = writeln!(out, "\nentity \"{label}\" as {} {{", describe.name);
    let (ids, rest): (Vec<_>, Vec<_>) = fields.into_iter().partition(|f| f.name == "Id");
    for field in &ids {
        write_field(out, field);
    }
    if !ids.is_empty() && !rest.is_empty() {
        out.push_str("  --\n");
    }
    for field in &rest {
        write_field(out, field);
    }
    out.push_str("}\n");
}

fn write_field(out: &mut String, field: &FieldDescribe) {
    let required = if field.nillable { "" } else { "* " };
    let ty = serde_json::to_value(&field.type_)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "string".to_string());
    let _ = writeln!(out, "  {required}{} : {ty}", field.name);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::test_support::{describe, field, id_field, reference};

    #[test]
    fn draws_entities_and_edges_inside_the_set() {
        let account = describe(
            "Account",
            vec![
                FieldDescribe {
                    nillable: false,
                    ..field("Name", FieldType::String)
                },
                id_field(),
                reference("ParentId", "Account"),
            ],
        );
        let line = describe(
            "Line__c",
            vec![
                id_field(),
                FieldDescribe {
                    nillable: false,
                    cascade_delete: true,
                    ..reference("Account__c", "Account")
                },
                reference("Owner__c", "User"),
                field("Qty__c", FieldType::Double),
            ],
        );
        let expected = "@startuml\nhide circle\nskinparam linetype ortho\n\
\nentity \"Account\" as Account {\n  * Id : id\n  --\n  * Name : string\n  ParentId : reference\n}\n\
\nentity \"Line__c\" as Line__c {\n  * Id : id\n  --\n  * Account__c : reference\n  Owner__c : reference\n  Qty__c : double\n}\n\
\nAccount }o--o| Account : ParentId\nLine__c }o--|| Account : Account__c\n@enduml\n";
        assert_eq!(generate_plantuml(&[line, account]), expected);
    }

    #[test]
    fn empty_input_is_an_empty_diagram() {
        assert_eq!(
            generate_plantuml(&[]),
            "@startuml\nhide circle\nskinparam linetype ortho\n@enduml\n"
        );
    }
}
