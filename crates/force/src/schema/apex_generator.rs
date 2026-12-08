//! Apex DTO class generator.
//!
//! Emits a plain Apex class with one public property per field and a
//! `fromSObject` factory that copies the fields a record has populated.
//! Apex identifiers can't hold `__` or end in `_`, so `My_Field__c` becomes
//! `My_Field_c`; keywords get a `Field` suffix (`Order` -> `OrderField`).
//! `JSON.serialize` of the DTO therefore uses these property names.

use crate::types::describe::{FieldDescribe, FieldType, SObjectDescribe};
use std::collections::HashSet;
use std::fmt::Write;

/// Generates an Apex DTO class (`<Object>Dto`) for `describe`.
#[must_use]
pub fn generate_apex_class(describe: &SObjectDescribe) -> String {
    let mut out = String::with_capacity(describe.fields.len() * 128);
    write_apex_class(&mut out, describe);
    out
}

/// Writes an Apex DTO class for `describe` to `out`.
pub fn write_apex_class(out: &mut String, describe: &SObjectDescribe) {
    let mut fields: Vec<&FieldDescribe> = describe.fields.iter().collect();
    fields.sort_by(|a, b| crate::schema::cmp_field_names(&a.name, &b.name));

    let mut used = HashSet::new();
    let props: Vec<(String, &'static str, &str)> = fields
        .iter()
        .map(|f| {
            (
                unique(&apex_identifier(&f.name), &mut used),
                apex_type(&f.type_),
                f.name.as_str(),
            )
        })
        .collect();

    let class = format!("{}Dto", apex_identifier(&describe.name));
    let _ = writeln!(out, "/** DTO for the {} SObject. */", describe.name);
    let _ = writeln!(out, "public class {class} {{");
    for (ident, ty, _) in &props {
        let _ = writeln!(out, "    public {ty} {ident};");
    }
    out.push('\n');
    let _ = writeln!(
        out,
        "    /** Copies the fields `record` has populated (queried or set). */"
    );
    let _ = writeln!(
        out,
        "    public static {class} fromSObject(SObject record) {{"
    );
    let _ = writeln!(
        out,
        "        Map<String, Object> values = record.getPopulatedFieldsAsMap();"
    );
    let _ = writeln!(out, "        {class} dto = new {class}();");
    for (ident, ty, api) in &props {
        let _ = writeln!(
            out,
            "        if (values.containsKey('{api}')) dto.{ident} = ({ty}) values.get('{api}');"
        );
    }
    out.push_str("        return dto;\n    }\n}\n");
}

fn apex_type(ft: &FieldType) -> &'static str {
    match ft {
        FieldType::Id | FieldType::Reference => "Id",
        FieldType::Boolean => "Boolean",
        FieldType::Int => "Integer",
        FieldType::Double | FieldType::Currency | FieldType::Percent => "Decimal",
        FieldType::Date => "Date",
        FieldType::Datetime => "Datetime",
        FieldType::Time => "Time",
        FieldType::Base64 => "Blob",
        // AnyType: history OldValue/NewValue hold strings, numbers or booleans.
        FieldType::Address | FieldType::Location | FieldType::AnyType => "Object",
        _ => "String",
    }
}

/// Apex reserved words that can collide with field or object names.
/// Apex is case-insensitive, so the check lowercases.
const RESERVED: &[&str] = &[
    "abstract",
    "activate",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "autonomous",
    "begin",
    "bigdecimal",
    "blob",
    "boolean",
    "break",
    "bulk",
    "by",
    "byte",
    "case",
    "cast",
    "catch",
    "char",
    "class",
    "collect",
    "commit",
    "const",
    "continue",
    "currency",
    "date",
    "datetime",
    "decimal",
    "default",
    "delete",
    "desc",
    "do",
    "double",
    "else",
    "end",
    "enum",
    "exception",
    "exit",
    "export",
    "extends",
    "false",
    "final",
    "finally",
    "float",
    "for",
    "from",
    "global",
    "goto",
    "group",
    "having",
    "hint",
    "if",
    "implements",
    "import",
    "in",
    "inner",
    "insert",
    "instanceof",
    "int",
    "integer",
    "interface",
    "into",
    "join",
    "like",
    "limit",
    "list",
    "long",
    "loop",
    "map",
    "merge",
    "new",
    "not",
    "null",
    "nulls",
    "number",
    "object",
    "of",
    "on",
    "or",
    "order",
    "outer",
    "override",
    "package",
    "parallel",
    "pragma",
    "private",
    "protected",
    "public",
    "retrieve",
    "return",
    "rollback",
    "select",
    "set",
    "short",
    "sobject",
    "sort",
    "static",
    "string",
    "super",
    "switch",
    "synchronized",
    "system",
    "testmethod",
    "then",
    "this",
    "throw",
    "time",
    "transaction",
    "trigger",
    "true",
    "try",
    "undelete",
    "update",
    "upsert",
    "using",
    "virtual",
    "void",
    "webservice",
    "when",
    "where",
    "while",
];

/// `My_Field__c` -> `My_Field_c`; keywords get a `Field` suffix; a leading
/// digit or underscore gets an `f` prefix.
fn apex_identifier(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        let c = if c.is_ascii_alphanumeric() { c } else { '_' };
        if c == '_' && (out.is_empty() || out.ends_with('_')) {
            continue;
        }
        out.push(c);
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, 'f');
    }
    if RESERVED.contains(&out.to_ascii_lowercase().as_str()) {
        out.push_str("Field");
    }
    out
}

/// Apex names are case-insensitive, so uniqueness is checked lowercased.
fn unique(ident: &str, used: &mut HashSet<String>) -> String {
    let mut candidate = ident.to_string();
    let mut n = 2;
    while !used.insert(candidate.to_ascii_lowercase()) {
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
    fn generates_dto_with_factory() {
        let d = describe(
            "Invoice__c",
            vec![
                id_field(),
                field("Amount__c", FieldType::Currency),
                reference("Account__c", "Account"),
                field("Order", FieldType::String),
                field("Paid__c", FieldType::Boolean),
            ],
        );
        let expected = r"/** DTO for the Invoice__c SObject. */
public class Invoice_cDto {
    public Id Id;
    public Id Account_c;
    public Decimal Amount_c;
    public String OrderField;
    public Boolean Paid_c;

    /** Copies the fields `record` has populated (queried or set). */
    public static Invoice_cDto fromSObject(SObject record) {
        Map<String, Object> values = record.getPopulatedFieldsAsMap();
        Invoice_cDto dto = new Invoice_cDto();
        if (values.containsKey('Id')) dto.Id = (Id) values.get('Id');
        if (values.containsKey('Account__c')) dto.Account_c = (Id) values.get('Account__c');
        if (values.containsKey('Amount__c')) dto.Amount_c = (Decimal) values.get('Amount__c');
        if (values.containsKey('Order')) dto.OrderField = (String) values.get('Order');
        if (values.containsKey('Paid__c')) dto.Paid_c = (Boolean) values.get('Paid__c');
        return dto;
    }
}
";
        assert_eq!(generate_apex_class(&d), expected);
    }

    #[test]
    fn any_type_stays_an_object() {
        let d = describe(
            "AccountHistory",
            vec![field("NewValue", FieldType::AnyType)],
        );
        let apex = generate_apex_class(&d);
        assert!(apex.contains("    public Object NewValue;"));
        assert!(apex.contains("dto.NewValue = (Object) values.get('NewValue');"));
    }

    #[test]
    fn identifiers_follow_apex_rules() {
        assert_eq!(apex_identifier("pkg__Field__c"), "pkg_Field_c");
        assert_eq!(apex_identifier("_x_"), "x");
        assert_eq!(apex_identifier("9Lives__c"), "f9Lives_c");
        assert_eq!(apex_identifier("Limit"), "LimitField");
        let mut used = HashSet::new();
        assert_eq!(unique("Foo", &mut used), "Foo");
        assert_eq!(unique("FOO", &mut used), "FOO2");
    }
}
