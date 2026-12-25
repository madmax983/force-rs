//! `#[derive(SObject)]` and `soql!` through the public API.

#![cfg(feature = "macros")]
#![allow(dead_code)]

use std::cell::Cell;
use std::collections::{BTreeSet, HashSet};

use force::api::{SoqlQueryBuilder, escape_soql};
use force::error::{ForceError, Result};
use force::types::{QueryResult, SalesforceId};
use force::{SObject, Soql, ToSoql, soql};
use proptest::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[allow(non_snake_case, clippy::doc_markdown)]
mod generated {
    include!("fixtures/generated_sobject.rs");
}

#[derive(Debug, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct User {
    name: String,
    #[force(parent)]
    manager: Option<Manager>,
}

#[derive(Debug, Deserialize, SObject)]
#[force(object = "User")]
struct Manager {
    #[serde(rename = "Email")]
    email: String,
}

#[derive(Debug, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Audit {
    created_date: String,
}

#[derive(Debug, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
#[force(object = "Account")]
struct Customer {
    #[serde(rename = "attributes")]
    attributes: serde_json::Value,
    id: String,
    annual_revenue: Option<f64>,
    r#type: Option<String>,
    #[serde(rename = "Tier__c")]
    tier: Option<String>,
    #[force(parent)]
    owner: Option<User>,
    #[force(parent)]
    #[serde(rename = "Region__r")]
    region: Option<Region>,
    #[serde(flatten)]
    audit: Audit,
    #[serde(skip)]
    cached: bool,
    #[force(skip)]
    contacts: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
#[force(object = "Region__c")]
struct Region {
    name: String,
}

#[derive(Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Tagged<T> {
    id: T,
}

#[test]
fn derive_selects_what_the_struct_reads() -> anyhow::Result<()> {
    assert_eq!(Customer::NAME, "Account");
    assert_eq!(
        Customer::select().where_eq("Name", "O'Brien").build(),
        r"SELECT Id, AnnualRevenue, Type, Tier__c, Owner.Name, Owner.Manager.Email, Region__r.Name, CreatedDate FROM Account WHERE Name = 'O\'Brien'"
    );

    let customer: Customer = serde_json::from_value(json!({
        "attributes": { "type": "Account" },
        "Id": "001000000000001AAA",
        "AnnualRevenue": 12.5,
        "Type": "Customer",
        "Tier__c": "Gold",
        "Owner": { "Name": "Jo", "Manager": { "Email": "m@example.com" } },
        "Region__r": { "Name": "West" },
        "CreatedDate": "2026-01-01T00:00:00.000+0000",
    }))?;
    assert_eq!(customer.annual_revenue, Some(12.5));
    assert_eq!(customer.r#type.as_deref(), Some("Customer"));
    assert_eq!(customer.tier.as_deref(), Some("Gold"));
    assert_eq!(customer.region.map(|r| r.name).as_deref(), Some("West"));
    assert_eq!(customer.audit.created_date, "2026-01-01T00:00:00.000+0000");
    let manager = customer.owner.and_then(|owner| owner.manager);
    assert_eq!(manager.map(|m| m.email).as_deref(), Some("m@example.com"));
    Ok(())
}

#[test]
fn derive_supports_generics_and_generated_structs() {
    assert_eq!(<Tagged<String>>::fields(), ["Id"]);
    assert_eq!(
        generated::StoreC::select().build(),
        "SELECT Id, Region__c, Revenue__c, Total__c FROM Store__c"
    );
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, SObject)]
#[serde(rename_all(serialize = "camelCase", deserialize = "PascalCase"))]
#[force(object = "Invoice__c")]
struct Invoice {
    id: String,
    name: String,
    created_date: Option<String>,
    #[serde(rename = "Amount__c")]
    amount: Option<f64>,
    #[serde(rename = "Note__c")]
    note: Option<String>,
    #[serde(rename = "Key__c")]
    key: Option<String>,
    #[serde(rename = "Total__c")]
    #[force(read_only)]
    total: Option<f64>,
    #[serde(rename = "Account__c")]
    #[force(create_only)]
    account_id: Option<String>,
    #[serde(rename = "Account__r")]
    #[force(parent)]
    account: Option<Payer>,
    #[serde(rename = "Lines__r")]
    #[force(children)]
    lines: Option<QueryResult<Line>>,
    #[serde(flatten)]
    address: Address,
    #[force(skip)]
    #[serde(default)]
    cached: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
#[force(object = "Account")]
struct Payer {
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
#[force(object = "Line__c")]
struct Line {
    name: String,
    #[serde(rename = "Taxes__r")]
    #[force(children)]
    taxes: Option<QueryResult<Tax>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
#[force(object = "Tax__c")]
struct Tax {
    name: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Address {
    city: Option<String>,
    #[force(read_only)]
    geo_code: Option<String>,
}

fn invoice() -> Invoice {
    Invoice {
        id: "a00000000000001AAA".into(),
        name: "INV-1".into(),
        created_date: Some("2026-12-23T00:00:00.000+0000".into()),
        amount: Some(10.0),
        key: Some("k1".into()),
        total: Some(12.0),
        account_id: Some("001000000000001AAA".into()),
        account: Some(Payer {
            name: "Acme".into(),
        }),
        lines: Some(QueryResult::new(0, true, vec![])),
        address: Address {
            city: Some("Oslo".into()),
            geo_code: Some("x".into()),
        },
        cached: true,
        ..Invoice::default()
    }
}

/// Only the fields that Salesforce accepts are sent, under their own names. `note`
/// is `None`, so Salesforce keeps its value.
#[test]
fn write_bodies_hold_only_writable_fields() -> anyhow::Result<()> {
    let mut expected =
        json!({ "Name": "INV-1", "Amount__c": 10.0, "Key__c": "k1", "City": "Oslo" });
    assert_eq!(invoice().to_update()?, expected);
    expected["Account__c"] = json!("001000000000001AAA");
    assert_eq!(invoice().to_insert()?, expected);
    if let Some(fields) = expected.as_object_mut() {
        fields.remove("Key__c");
    }
    assert_eq!(invoice().to_upsert("Key__c")?, expected);
    Ok(())
}

#[test]
fn an_update_clears_fields_by_their_salesforce_name() -> anyhow::Result<()> {
    assert_eq!(
        invoice().to_update_clearing(&["Note__c", "Amount__c"])?,
        json!({
            "Name": "INV-1", "Amount__c": null, "Note__c": null, "Key__c": "k1", "City": "Oslo"
        })
    );
    // Read-only, create-only, misspelled, and named as Rust or serde name it.
    for field in ["Id", "Total__c", "Account__c", "Nmae", "name", "note"] {
        let result = invoice().to_update_clearing(&[field]);
        assert!(
            matches!(result, Err(ForceError::InvalidInput(m)) if m.contains(field)),
            "{field}"
        );
    }
    Ok(())
}

#[test]
fn write_bodies_need_a_json_object() {
    #[derive(Clone, Serialize, SObject)]
    #[serde(into = "String")]
    struct Text {
        #[serde(rename = "Name")]
        name: String,
    }
    impl From<Text> for String {
        fn from(text: Text) -> Self {
            text.name
        }
    }
    let text = Text { name: "a".into() };
    assert!(matches!(text.to_update(), Err(ForceError::InvalidInput(_))));
}

#[test]
fn children_are_selected_and_read() -> anyhow::Result<()> {
    assert_eq!(Invoice::CHILD_LEVELS, 2);
    assert_eq!(
        Invoice::select().limit(1).build(),
        "SELECT Id, Name, CreatedDate, Amount__c, Note__c, Key__c, Total__c, Account__c, \
         Account__r.Name, City, GeoCode, \
         (SELECT Name, (SELECT Name FROM Taxes__r) FROM Lines__r) FROM Invoice__c LIMIT 1"
    );
    assert_eq!(
        Line::select()
            .select_children("Taxes__r", Tax::select().where_eq("Name", "VAT"))
            .build(),
        "SELECT Name, (SELECT Name FROM Taxes__r WHERE Name = 'VAT') FROM Line__c"
    );

    let line: Line = serde_json::from_value(json!({
        "Name": "L1",
        "Taxes__r": { "totalSize": 1, "done": true, "records": [{ "Name": "VAT" }] },
    }))?;
    let taxes = line.taxes.into_iter().flatten().map(|tax| tax.name);
    assert_eq!(taxes.collect::<Vec<_>>(), ["VAT"]);
    let line: Line = serde_json::from_value(json!({ "Name": "L2", "Taxes__r": null }))?;
    assert!(line.taxes.is_none());
    Ok(())
}

#[test]
fn a_flattened_struct_and_a_struct_of_only_children_can_select_children() {
    #[derive(Deserialize, SObject)]
    #[force(object = "Line__c")]
    struct Outer {
        #[serde(flatten)]
        inner: Inner,
    }
    #[derive(Deserialize, SObject)]
    struct Inner {
        #[serde(rename = "Taxes__r")]
        #[force(children)]
        taxes: QueryResult<Tax>,
    }
    assert_eq!(Outer::CHILD_LEVELS, 1);
    assert_eq!(
        Outer::select().build(),
        "SELECT (SELECT Name FROM Taxes__r) FROM Line__c"
    );
}

#[test]
fn soql_binds_every_supported_type() -> anyhow::Result<()> {
    let id = SalesforceId::new("001000000000001AAA")?;
    let since: jiff::Timestamp = "2026-12-22T19:00:00.123456Z".parse()?;
    let day = jiff::civil::date(2026, 1, 2);
    let missing: Option<&str> = None;
    let cow = std::borrow::Cow::Borrowed("c");
    let owned = String::from("s");
    let (n, x, y) = (3_u8, -1.5_f64, 2.0_f32);
    let some = Some(true);
    let query = soql!(
        "Id = {id} AND A > {since} AND B = {day} AND C = {missing} AND D = {cow} \
         AND E = {owned} AND F = LAST_N_DAYS:{n} AND G < {x} AND H = {y} AND I = {some} LIMIT {n}"
    )?;
    assert_eq!(
        query.as_str(),
        "Id = '001000000000001AAA' AND A > 2026-12-22T19:00:00.123Z AND B = 2026-01-02 \
         AND C = null AND D = 'c' AND E = 's' AND F = LAST_N_DAYS:3 AND G < -1.5 AND H = 2 \
         AND I = true LIMIT 3"
    );
    Ok(())
}

#[test]
fn soql_binds_lists() -> Result<()> {
    let array = ["a", "b'"];
    let vec = vec![1, 2];
    let slice: &[i32] = &vec;
    let sorted = BTreeSet::from(["x"]);
    let hashed = HashSet::from([7]);
    let query = soql!(
        "A IN {array} AND B NOT IN {vec} AND C IN {slice} AND D INCLUDES {sorted} \
         AND E EXCLUDES {hashed} AND F IN ({one}, 'z')",
        one = "y"
    )?;
    assert_eq!(
        query.as_str(),
        r"A IN ('a', 'b\'') AND B NOT IN (1, 2) AND C IN (1, 2) AND D INCLUDES ('x') AND E EXCLUDES (7) AND F IN ('y', 'z')"
    );
    Ok(())
}

#[test]
fn soql_refuses_values_with_no_literal() {
    let empty: [&str; 0] = [];
    let empty = soql!("A IN {empty}");
    assert!(matches!(empty, Err(ForceError::InvalidInput(m)) if m.contains("empty list")));
    for bad in [f64::NAN, f64::INFINITY] {
        assert!(matches!(
            soql!("A = {bad}"),
            Err(ForceError::InvalidInput(_))
        ));
    }
    assert!(soql!("A = {bad}", bad = f32::NEG_INFINITY).is_err());
}

#[test]
fn soql_arguments_are_expressions_evaluated_once() -> Result<()> {
    let calls = Cell::new(0);
    let next = || {
        calls.set(calls.get() + 1);
        calls.get()
    };
    let (a, b) = (1, 2);
    let query = soql!("A = {x} OR B = {x} OR C = {sum}", x = next(), sum = a + b,)?;
    assert_eq!(query.as_str(), "A = 1 OR B = 1 OR C = 3");
    assert_eq!(calls.get(), 1);
    assert_eq!(soql!("SELECT Id FROM A")?.as_str(), "SELECT Id FROM A");
    Ok(())
}

#[test]
fn soql_is_a_query_string() -> Result<()> {
    fn query(soql: &str) -> usize {
        soql.len()
    }
    let text: Soql = soql!("A = 1")?;
    assert_eq!(query(&text), 5);
    assert_eq!(text.as_ref(), "A = 1");
    assert_eq!(text.to_string(), "A = 1");
    assert_eq!(String::from(text.clone()), text.into_string());
    Ok(())
}

#[test]
fn where_soql_keeps_an_or_inside_its_parentheses() -> Result<()> {
    let min = 5;
    assert_eq!(
        Region::select()
            .where_eq("Name", "West")
            .where_soql(soql!("A > {min} OR B = null")?)
            .build(),
        "SELECT Name FROM Region__c WHERE Name = 'West' AND (A > 5 OR B = null)"
    );
    Ok(())
}

#[test]
fn own_types_can_be_bound() -> Result<()> {
    enum Rating {
        Hot,
    }
    impl ToSoql for Rating {
        fn write_soql(&self, out: &mut String) -> Result<()> {
            match self {
                Self::Hot => "Hot".write_soql(out),
            }
        }
    }
    let query = soql!("Rating IN {all}", all = [Rating::Hot])?;
    assert_eq!(query.as_str(), "Rating IN ('Hot')");
    Ok(())
}

/// Reads one SOQL string literal and returns its text and what follows it.
fn read_literal(soql: &str) -> Option<(String, &str)> {
    let mut chars = soql.strip_prefix('\'')?.char_indices();
    let mut text = String::new();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => text.push(chars.next()?.1),
            '\'' => return Some((text, &soql[at + 2..])),
            c => text.push(c),
        }
    }
    None
}

proptest! {
    /// Any text stays inside its own literal and reads back unchanged.
    #[test]
    fn bound_text_never_leaves_its_literal(a in any::<String>(), b in r#"['"\\{} a]{0,12}"#) {
        let query = soql!("A = {a} AND B IN {list}", list = [&b, &a])?;
        let rest = query.strip_prefix("A = ").unwrap_or_default();
        let (first, rest) = read_literal(rest).unwrap_or_default();
        let (second, rest) = read_literal(rest.strip_prefix(" AND B IN (").unwrap_or_default())
            .unwrap_or_default();
        let (third, rest) = read_literal(rest.strip_prefix(", ").unwrap_or_default())
            .unwrap_or_default();
        prop_assert_eq!((&first, &second, &third, rest), (&a, &b, &a, ")"));
    }

    /// `soql!` and the builder write the same literal.
    #[test]
    fn soql_and_the_builder_agree(value in any::<String>()) {
        let bound = soql!("SELECT Id FROM A WHERE B = {value}")?;
        let built = SoqlQueryBuilder::new().select(&["Id"]).from("A").where_eq("B", &value).build();
        prop_assert_eq!(bound.as_str(), built);
        prop_assert!(bound.contains(&escape_soql(&value)));
    }
}

#[test]
fn id_key_is_the_name_that_serde_writes() {
    #[derive(Serialize, SObject)]
    #[force(object = "Account")]
    struct Renamed {
        #[serde(rename(serialize = "record_id", deserialize = "Id"))]
        id: String,
    }

    #[derive(Serialize, SObject)]
    #[force(object = "Account")]
    struct Flattened {
        #[serde(rename = "Name")]
        name: String,
        #[serde(flatten)]
        rest: Renamed,
    }

    #[derive(Serialize, SObject)]
    #[force(object = "Account")]
    struct WithoutId {
        #[serde(rename = "Name")]
        name: String,
    }

    assert_eq!(Renamed::id_key(), Some("record_id"));
    assert_eq!(Flattened::id_key(), Some("record_id"));
    assert_eq!(WithoutId::id_key(), None);
}

#[derive(Debug, Default, Serialize, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Task {
    subject: String,
    #[force(lookup = "Contact:Who.Erp_Id__c")]
    who_key: Option<String>,
    #[force(lookup = "Project__r.Number__c", create_only)]
    project_number: Option<u32>,
}

#[test]
fn a_lookup_links_a_parent_by_its_external_id() -> anyhow::Result<()> {
    assert_eq!(Task::select().build(), "SELECT Subject FROM Task");
    let task = Task {
        subject: "Call".into(),
        who_key: Some("C-1".into()),
        project_number: Some(7),
    };
    let mut expected = json!({
        "Subject": "Call",
        "Who": { "attributes": { "type": "Contact" }, "Erp_Id__c": "C-1" },
        "Project__r": { "Number__c": 7 },
    });
    assert_eq!(task.to_insert()?, expected);
    if let Some(fields) = expected.as_object_mut() {
        fields.remove("Project__r");
    }
    assert_eq!(task.to_update()?, expected);
    assert_eq!(Task::default().to_update()?, json!({ "Subject": "" }));
    assert!(task.to_update_clearing(&["Contact:Who.Erp_Id__c"]).is_err());

    // A query does not return it, and reading the record still works.
    let read: Task = serde_json::from_value(json!({ "Subject": "Call" }))?;
    assert!(read.who_key.is_none());
    Ok(())
}
