//! Edge cases for the SOAP result types: `SObject` accessors and the
//! DOM-to-type parsers that stand in for deserialization.
#![allow(clippy::needless_raw_string_hashes)]

use super::*;
use crate::test_utils::must::Must;

const NS: &str = r#" xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/" xmlns="urn:partner.soap.sforce.com" xmlns:sf="urn:sobject.partner.soap.sforce.com" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance""#;

fn body(inner: &str) -> String {
    format!("<soapenv:Envelope{NS}><soapenv:Body>{inner}</soapenv:Body></soapenv:Envelope>")
}

// ── SObject accessors ────────────────────────────────────────────────

#[test]
fn sobject_new_is_empty_with_type() {
    let obj = SObject::new("Account");
    assert_eq!(obj.sobject_type, "Account");
    assert_eq!(obj.fields, Vec::new());
    assert_eq!(obj.fields_to_null, Vec::<String>::new());
    assert_eq!(obj.relationships, Vec::new());
    assert_eq!(
        obj,
        SObject {
            sobject_type: "Account".into(),
            ..SObject::default()
        }
    );
}

#[test]
fn sobject_builders_append_in_order() {
    let mut obj = SObject::new("Account")
        .with_field("Name", "Acme")
        .with_null_field("Phone")
        .with_null_field("Fax");
    obj.set_field("Industry", "Tech");

    assert_eq!(
        obj.fields,
        vec![
            ("Name".to_string(), Some("Acme".to_string())),
            ("Industry".to_string(), Some("Tech".to_string())),
        ]
    );
    assert_eq!(obj.fields_to_null, ["Phone", "Fax"]);
}

#[test]
fn sobject_get_matches_exact_name_and_first_wins() {
    let mut obj = SObject::new("Account")
        .with_field("Name", "first")
        .with_field("Name", "second")
        .with_field("NameX", "other");
    obj.fields.push(("Nil__c".into(), None));

    assert_eq!(obj.get("Name"), Some("first"));
    assert_eq!(obj.get("NameX"), Some("other"));
    assert_eq!(obj.get("name"), None, "names are case-sensitive");
    assert_eq!(obj.get("Nam"), None);
    assert_eq!(obj.get("Nil__c"), None, "a nil field reads as None");
    assert_eq!(obj.get("Missing"), None);
}

#[test]
fn sobject_id_reads_the_id_field_only() {
    assert_eq!(SObject::new("Account").id(), None);
    let obj = SObject::new("Account")
        .with_field("ExternalId", "E-1")
        .with_field("Id", "001000000000001AAA");
    assert_eq!(obj.id(), Some("001000000000001AAA"));
}

#[test]
fn sobject_related_and_children_do_not_cross_variants() {
    let children = QueryResult {
        done: true,
        query_locator: None,
        size: 1,
        records: vec![SObject::new("Contact").with_field("LastName", "Doe")],
    };
    let mut obj = SObject::new("Account")
        .with_relationship("Owner", SObject::new("User").with_field("Name", "Ann"));
    obj.relationships
        .push(("Contacts".into(), Relationship::Records(children.clone())));

    assert_eq!(
        obj.related("Owner").and_then(|o| o.get("Name")),
        Some("Ann")
    );
    assert_eq!(obj.children("Contacts"), Some(&children));
    assert!(
        obj.related("Contacts").is_none(),
        "child result is not a parent"
    );
    assert!(
        obj.children("Owner").is_none(),
        "parent is not a child result"
    );
    assert!(obj.relationship("Missing").is_none());
    assert!(obj.related("Missing").is_none());
    assert!(obj.children("Missing").is_none());
}

// ── Parsers ──────────────────────────────────────────────────────────

#[test]
fn parse_document_rejects_malformed_xml() {
    let result = parse::parse_query_result("<a><b></a>");
    assert!(
        matches!(&result, Err(crate::error::ForceError::InvalidInput(m)) if m.contains("failed to parse SOAP response XML")),
        "got {result:?}"
    );
}

#[test]
fn parse_query_result_without_result_is_empty_and_done() {
    let parsed = parse::parse_query_result(&body("<queryResponse/>")).must();
    assert_eq!(
        parsed,
        QueryResult {
            done: true,
            query_locator: None,
            size: 0,
            records: Vec::new(),
        }
    );
}

#[test]
fn parse_query_result_reads_locator_and_ignores_nil_or_blank_locators() {
    let page = |locator: &str| {
        body(&format!(
            "<queryResponse><result><done>false</done>{locator}<size>5000</size></result></queryResponse>"
        ))
    };

    let parsed = parse::parse_query_result(&page("<queryLocator>01gxx-2000</queryLocator>")).must();
    assert!(!parsed.done);
    assert_eq!(parsed.query_locator.as_deref(), Some("01gxx-2000"));
    assert_eq!(parsed.size, 5000);

    let nil = parse::parse_query_result(&page(r#"<queryLocator xsi:nil="true"/>"#)).must();
    assert_eq!(nil.query_locator, None);
    let blank = parse::parse_query_result(&page("<queryLocator>  </queryLocator>")).must();
    assert_eq!(blank.query_locator, None);
}

#[test]
fn parse_query_result_defaults_bad_done_and_size() {
    // An unparseable `done` defaults to true and an unparseable `size` to 0,
    // so a malformed page can never loop on `query_more`.
    let parsed = parse::parse_query_result(&body(
        "<queryResponse><result><done>maybe</done><size>lots</size></result></queryResponse>",
    ))
    .must();
    assert!(parsed.done);
    assert_eq!(parsed.size, 0);
}

#[test]
fn parse_record_dedupes_id_trims_values_and_keeps_nil_as_none() {
    let xml = body(
        r#"<queryResponse><result><done>true</done><records xsi:type="sf:sObject"><sf:type>Account</sf:type><sf:Id>001A</sf:Id><sf:Id>001A</sf:Id><sf:Name>  Smith &amp; Sons  </sf:Name><sf:Phone xsi:nil="true"/><sf:Fax></sf:Fax><sf:Owner xsi:nil="true"/></records><size>1</size></result></queryResponse>"#,
    );
    let parsed = parse::parse_query_result(&xml).must();
    let record = &parsed.records[0];

    assert_eq!(record.sobject_type, "Account");
    assert_eq!(
        record.fields,
        vec![
            ("Id".to_string(), Some("001A".to_string())),
            ("Name".to_string(), Some("Smith & Sons".to_string())),
            ("Phone".to_string(), None),
            ("Fax".to_string(), Some(String::new())),
            ("Owner".to_string(), None),
        ]
    );
    assert!(
        record.relationships.is_empty(),
        "nil relationship stays a field"
    );
}

#[test]
fn parse_save_results_handles_missing_ids_and_multiple_errors() {
    let xml = body(
        r#"<createResponse><result><id>001A</id><success>true</success></result><result><id xsi:nil="true"/><success>false</success><errors><statusCode>REQUIRED_FIELD_MISSING</statusCode><message>Required fields are missing</message><fields>Name</fields><fields>Industry</fields></errors><errors><statusCode>FIELD_INTEGRITY_EXCEPTION</statusCode><message>bad</message></errors></result><result><success>yes</success></result></createResponse>"#,
    );
    let results = parse::parse_save_results(&xml).must();
    assert_eq!(results.len(), 3);

    assert_eq!(results[0].id.as_deref(), Some("001A"));
    assert!(results[0].success);
    assert_eq!(results[0].errors, Vec::new());

    assert_eq!(results[1].id, None, "empty id element is no id");
    assert!(!results[1].success);
    assert_eq!(
        results[1].errors,
        vec![
            SoapError {
                status_code: "REQUIRED_FIELD_MISSING".into(),
                message: "Required fields are missing".into(),
                fields: vec!["Name".into(), "Industry".into()],
            },
            SoapError {
                status_code: "FIELD_INTEGRITY_EXCEPTION".into(),
                message: "bad".into(),
                fields: Vec::new(),
            },
        ]
    );

    assert_eq!(results[2].id, None);
    assert!(!results[2].success, "a non-boolean success is not success");
}

#[test]
fn parse_upsert_and_delete_results_default_flags_to_false() {
    let upsert = parse::parse_upsert_results(&body(
        "<upsertResponse><result><id>001A</id><success>true</success></result><result><created>true</created><id>001B</id><success>true</success></result></upsertResponse>",
    ))
    .must();
    assert!(!upsert[0].created, "a missing created flag is an update");
    assert!(upsert[1].created);
    assert_eq!(upsert[1].id.as_deref(), Some("001B"));

    let delete = parse::parse_delete_results(&body(
        "<deleteResponse><result><id>001A</id></result></deleteResponse>",
    ))
    .must();
    assert_eq!(delete[0].id.as_deref(), Some("001A"));
    assert!(!delete[0].success);
}

#[test]
fn parse_retrieve_drops_nil_slots_but_optional_keeps_positions() {
    let xml = body(
        r#"<retrieveResponse><result xsi:type="sf:sObject"><sf:type>Account</sf:type><sf:Id>001A</sf:Id></result><result xsi:nil="true"/><result xsi:type="sf:sObject"><sf:type>Account</sf:type><sf:Id>001C</sf:Id></result></retrieveResponse>"#,
    );

    let records = parse::parse_retrieve(&xml).must();
    let ids: Vec<_> = records.iter().map(SObject::id).collect();
    assert_eq!(ids, [Some("001A"), Some("001C")]);

    let slots = parse::parse_retrieve_optional(&xml).must();
    let ids: Vec<_> = slots
        .iter()
        .map(|slot| slot.as_ref().and_then(SObject::id))
        .collect();
    assert_eq!(ids, [Some("001A"), None, Some("001C")]);
}

#[test]
fn parse_search_result_reads_wrapped_and_bare_records() {
    let xml = body(
        r#"<searchResponse><result><searchRecords><record xsi:type="sf:sObject"><sf:type>Account</sf:type><sf:Id>001A</sf:Id></record></searchRecords><searchRecords><sf:type>Contact</sf:type><sf:Id>003B</sf:Id></searchRecords></result></searchResponse>"#,
    );
    let parsed = parse::parse_search_result(&xml).must();
    let got: Vec<_> = parsed
        .records
        .iter()
        .map(|r| (r.sobject_type.as_str(), r.id()))
        .collect();
    assert_eq!(got, [("Account", Some("001A")), ("Contact", Some("003B"))]);

    let empty = parse::parse_search_result(&body("<searchResponse/>")).must();
    assert_eq!(empty, SearchResult::default());
}
