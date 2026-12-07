//! Tests for relationships, merge, convertLead, passwords and limit info.
#![allow(clippy::needless_raw_string_hashes)]

use super::*;
use crate::error::ForceError;
use crate::test_utils::mock_auth::MockAuthenticator;
use crate::test_utils::must::Must;
use secrecy::{ExposeSecret, SecretString};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const EP: &str = "/services/Soap/u/68.0";
const NS: &str = concat!(
    r#" xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/""#,
    r#" xmlns="urn:partner.soap.sforce.com""#,
    r#" xmlns:sf="urn:sobject.partner.soap.sforce.com""#,
    r#" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance""#,
);

fn envelope(header: &str, body: &str) -> String {
    format!(
        "<soapenv:Envelope{NS}><soapenv:Header>{header}</soapenv:Header><soapenv:Body>{body}</soapenv:Body></soapenv:Envelope>"
    )
}

fn limits(current: i64) -> String {
    format!(
        "<LimitInfoHeader><limitInfo><current>{current}</current><limit>15000</limit><type>API REQUESTS</type></limitInfo></LimitInfoHeader>"
    )
}

async fn setup() -> (MockServer, crate::client::ForceClient<MockAuthenticator>) {
    let server = MockServer::start().await;
    let auth = MockAuthenticator::new("test_token", &server.uri());
    let client = crate::client::builder()
        .authenticate(auth)
        .build()
        .await
        .must();
    (server, client)
}

async fn respond(server: &MockServer, xml: String) {
    Mock::given(method("POST"))
        .and(path(EP))
        .respond_with(ResponseTemplate::new(200).set_body_string(xml))
        .mount(server)
        .await;
}

async fn sent_body(server: &MockServer) -> String {
    let requests = server.received_requests().await.must();
    String::from_utf8(requests.last().must().body.clone()).must()
}

/// A query result with a parent `Account`, a nil `Owner`, and a `Contacts`
/// child subquery holding two records.
const NESTED_QUERY: &str = r#"<queryResponse><result xsi:type="QueryResult"><done>true</done><queryLocator xsi:nil="true"/><records xsi:type="sf:sObject"><sf:type>Opportunity</sf:type><sf:Id>006A</sf:Id><sf:Id>006A</sf:Id><sf:Name>Big</sf:Name><sf:Account xsi:type="sf:sObject"><sf:type>Account</sf:type><sf:Id xsi:nil="true"/><sf:Name>Acme</sf:Name></sf:Account><sf:Owner xsi:nil="true"/><sf:Contacts xsi:type="QueryResult"><done>true</done><queryLocator xsi:nil="true"/><records xsi:type="sf:sObject"><sf:type>Contact</sf:type><sf:Id xsi:nil="true"/><sf:LastName>Doe</sf:LastName></records><records xsi:type="sf:sObject"><sf:type>Contact</sf:type><sf:Id xsi:nil="true"/><sf:LastName>Roe</sf:LastName></records><size>2</size></sf:Contacts></records><size>1</size></result></queryResponse>"#;

#[tokio::test]
async fn query_keeps_parent_and_child_relationships() {
    let (server, client) = setup().await;
    respond(&server, envelope("", NESTED_QUERY)).await;
    let result = client.soap().query("SELECT ...").await.must();
    let opp = &result.records[0];
    assert_eq!(opp.get("Name"), Some("Big"));
    assert_eq!(
        opp.related("Account").and_then(|a| a.get("Name")),
        Some("Acme")
    );
    assert_eq!(
        opp.related("Account").map(|a| a.sobject_type.as_str()),
        Some("Account")
    );
    // A nil parent stays a null field, not a relationship.
    assert!(opp.relationship("Owner").is_none());
    assert!(opp.fields.iter().any(|(n, v)| n == "Owner" && v.is_none()));
    let contacts = opp.children("Contacts").must();
    assert_eq!(contacts.size, 2);
    assert!(contacts.done);
    let names: Vec<_> = contacts
        .records
        .iter()
        .filter_map(|c| c.get("LastName"))
        .collect();
    assert_eq!(names, ["Doe", "Roe"]);
    assert!(opp.children("Account").is_none());
    assert!(opp.related("Contacts").is_none());
}

#[derive(serde::Deserialize, Debug, PartialEq)]
struct Acc {
    #[serde(rename = "Name")]
    name: String,
}

#[derive(serde::Deserialize, Debug, PartialEq)]
struct Con {
    #[serde(rename = "LastName")]
    last_name: String,
}

#[derive(serde::Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Children<T> {
    total_size: i64,
    done: bool,
    records: Vec<T>,
}

#[derive(serde::Deserialize, Debug, PartialEq)]
struct Opp {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Account")]
    account: Option<Acc>,
    #[serde(rename = "Owner")]
    owner: Option<Acc>,
    #[serde(rename = "Contacts")]
    contacts: Children<Con>,
}

#[tokio::test]
async fn typed_query_reads_relationships_in_rest_shape() {
    let (server, client) = setup().await;
    respond(&server, envelope("", NESTED_QUERY)).await;
    let opps: Vec<Opp> = client.soap().query_typed("SELECT ...").await.must();
    assert_eq!(
        opps,
        vec![Opp {
            name: "Big".into(),
            account: Some(Acc {
                name: "Acme".into()
            }),
            owner: None,
            contacts: Children {
                total_size: 2,
                done: true,
                records: vec![
                    Con {
                        last_name: "Doe".into()
                    },
                    Con {
                        last_name: "Roe".into()
                    }
                ],
            },
        }]
    );
}

#[tokio::test]
async fn create_sends_parent_reference_by_external_id() {
    let (server, client) = setup().await;
    respond(
        &server,
        envelope(
            "",
            "<createResponse><result><id>003A</id><success>true</success></result></createResponse>",
        ),
    )
    .await;
    let contact = SObject::new("Contact")
        .with_field("LastName", "Doe")
        .with_relationship(
            "Account",
            SObject::new("Account").with_field("Ext_Id__c", "A&1"),
        );
    client.soap().create(&[contact]).await.must();
    let body = sent_body(&server).await;
    assert!(
        body.contains("<urn:sObjects><sf:type>Contact</sf:type><sf:LastName>Doe</sf:LastName><sf:Account><sf:type>Account</sf:type><sf:Ext_Id__c>A&amp;1</sf:Ext_Id__c></sf:Account></urn:sObjects>"),
        "{body}"
    );
}

#[tokio::test]
async fn merge_sends_master_and_ids_and_parses_results() {
    let (server, client) = setup().await;
    respond(
        &server,
        envelope(
            "",
            "<mergeResponse><result><id>001M</id><mergedRecordIds>001B</mergedRecordIds><mergedRecordIds>001C</mergedRecordIds><success>true</success><updatedRelatedIds>003X</updatedRelatedIds></result><result><errors><statusCode>ENTITY_IS_DELETED</statusCode><message>gone</message></errors><id xsi:nil=\"true\"/><success>false</success></result></mergeResponse>",
        ),
    )
    .await;
    let mut first = MergeRequest::new("Account", "001M", ["001B", "001C"]);
    first.master_record.set_field("Name", "Merged");
    let second = MergeRequest::new("Account", "001N", ["001D"]);
    let results = client.soap().merge(&[first, second]).await.must();
    assert_eq!(results[0].id.as_deref(), Some("001M"));
    assert!(results[0].success);
    assert_eq!(results[0].merged_record_ids, ["001B", "001C"]);
    assert_eq!(results[0].updated_related_ids, ["003X"]);
    assert!(!results[1].success);
    assert!(results[1].id.is_none());
    assert_eq!(results[1].errors[0].status_code, "ENTITY_IS_DELETED");

    let body = sent_body(&server).await;
    assert!(
        body.contains("<urn:merge><urn:request><urn:masterRecord><sf:type>Account</sf:type><sf:Id>001M</sf:Id><sf:Name>Merged</sf:Name></urn:masterRecord><urn:recordToMergeIds>001B</urn:recordToMergeIds><urn:recordToMergeIds>001C</urn:recordToMergeIds></urn:request><urn:request>"),
        "{body}"
    );
}

#[tokio::test]
async fn merge_rejects_bad_requests_without_sending() {
    let (server, client) = setup().await;
    let soap = client.soap();
    let none = MergeRequest::new("Account", "001M", Vec::<String>::new());
    let three = MergeRequest::new("Account", "001M", ["a", "b", "c"]);
    let no_id = MergeRequest {
        master_record: SObject::new("Account"),
        record_to_merge_ids: vec!["001B".into()],
    };
    for bad in [vec![], vec![none], vec![three], vec![no_id]] {
        let err = soap.merge(&bad).await.err().must();
        assert!(matches!(err, ForceError::InvalidInput(_)), "{err}");
    }
    let too_many = vec![MergeRequest::new("Account", "001M", ["001B"]); 201];
    assert!(soap.merge(&too_many).await.is_err());
    assert!(server.received_requests().await.must().is_empty());
}

#[tokio::test]
async fn convert_lead_rejects_more_than_100_leads_without_sending() {
    let (server, client) = setup().await;
    let too_many = vec![LeadConvert::new("00QA", "Closed - Converted"); 101];
    let err = client.soap().convert_lead(&too_many).await.err().must();
    assert!(
        matches!(&err, ForceError::InvalidInput(m) if m.contains("1 to 100")),
        "{err}"
    );
    assert!(server.received_requests().await.must().is_empty());
}

#[tokio::test]
async fn convert_lead_sends_fields_in_wsdl_order_and_parses_results() {
    let (server, client) = setup().await;
    respond(
        &server,
        envelope(
            "",
            "<convertLeadResponse><result><accountId>001A</accountId><contactId>003A</contactId><leadId>00QA</leadId><opportunityId xsi:nil=\"true\"/><success>true</success></result></convertLeadResponse>",
        ),
    )
    .await;
    let convert = LeadConvert {
        account_id: Some("001A".into()),
        do_not_create_opportunity: Some(true),
        send_notification_email: Some(false),
        owner_id: Some("005A".into()),
        ..LeadConvert::new("00QA", "Closed - Converted")
    };
    let results = client.soap().convert_lead(&[convert]).await.must();
    assert_eq!(
        results,
        vec![LeadConvertResult {
            lead_id: Some("00QA".into()),
            account_id: Some("001A".into()),
            contact_id: Some("003A".into()),
            opportunity_id: None,
            related_person_account_id: None,
            success: true,
            errors: vec![],
        }]
    );
    let body = sent_body(&server).await;
    assert!(
        body.contains("<urn:convertLead><urn:leadConverts><urn:accountId>001A</urn:accountId><urn:convertedStatus>Closed - Converted</urn:convertedStatus><urn:doNotCreateOpportunity>true</urn:doNotCreateOpportunity><urn:leadId>00QA</urn:leadId><urn:ownerId>005A</urn:ownerId><urn:sendNotificationEmail>false</urn:sendNotificationEmail></urn:leadConverts></urn:convertLead>"),
        "{body}"
    );
}

#[tokio::test]
async fn convert_lead_rejects_missing_fields_and_empty_batches() {
    let (server, client) = setup().await;
    let soap = client.soap();
    assert!(soap.convert_lead(&[]).await.is_err());
    assert!(
        soap.convert_lead(&[LeadConvert::new("", "Done")])
            .await
            .is_err()
    );
    assert!(
        soap.convert_lead(&[LeadConvert::new("00Q", "")])
            .await
            .is_err()
    );
    assert!(server.received_requests().await.must().is_empty());
}

#[tokio::test]
async fn set_password_sends_escaped_password() {
    let (server, client) = setup().await;
    Mock::given(method("POST"))
        .and(path(EP))
        .and(body_string_contains(
            "<urn:setPassword><urn:userId>005A</urn:userId><urn:password>p&lt;w&amp;d</urn:password></urn:setPassword>",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(envelope(
            "",
            "<setPasswordResponse><result/></setPasswordResponse>",
        )))
        .expect(1)
        .mount(&server)
        .await;
    client
        .soap()
        .set_password("005A", &SecretString::from("p<w&d"))
        .await
        .must();
}

#[tokio::test]
async fn set_password_surfaces_policy_fault() {
    let (server, client) = setup().await;
    Mock::given(method("POST"))
        .and(path(EP))
        .respond_with(ResponseTemplate::new(500).set_body_string(envelope(
            "",
            "<soapenv:Fault><faultcode>sf:INVALID_NEW_PASSWORD</faultcode><faultstring>INVALID_NEW_PASSWORD: too short</faultstring></soapenv:Fault>",
        )))
        .mount(&server)
        .await;
    let err = client
        .soap()
        .set_password("005A", &SecretString::from("x"))
        .await
        .err()
        .must();
    assert!(err.to_string().contains("INVALID_NEW_PASSWORD"), "{err}");
}

#[tokio::test]
async fn reset_password_returns_generated_password() {
    let (server, client) = setup().await;
    respond(
        &server,
        envelope(
            "",
            "<resetPasswordResponse><result><password>Gen3rated!</password></result></resetPasswordResponse>",
        ),
    )
    .await;
    let password = client.soap().reset_password("005A").await.must();
    assert_eq!(password.expose_secret(), "Gen3rated!");
    assert!(
        sent_body(&server)
            .await
            .contains("<urn:resetPassword><urn:userId>005A</urn:userId></urn:resetPassword>")
    );
}

#[tokio::test]
async fn reset_password_without_password_is_an_error() {
    let (server, client) = setup().await;
    respond(
        &server,
        envelope(
            "",
            "<resetPasswordResponse><result/></resetPasswordResponse>",
        ),
    )
    .await;
    assert!(client.soap().reset_password("005A").await.is_err());
}

#[tokio::test]
async fn limit_info_is_shared_across_handlers_and_kept_when_absent() {
    let (server, client) = setup().await;
    assert_eq!(client.soap().last_limit_info(), Vec::<LimitInfo>::new());
    Mock::given(method("POST"))
        .and(path(EP))
        .respond_with(ResponseTemplate::new(200).set_body_string(envelope(
            &limits(42),
            "<getServerTimestampResponse><result><timestamp>2026-12-06T00:00:00.000Z</timestamp></result></getServerTimestampResponse>",
        )))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    respond(
        &server,
        envelope(
            "",
            "<getServerTimestampResponse><result><timestamp>2026-12-06T00:00:01.000Z</timestamp></result></getServerTimestampResponse>",
        ),
    )
    .await;
    client.soap().get_server_timestamp().await.must();
    let expected = vec![LimitInfo {
        limit_type: "API REQUESTS".into(),
        current: 42,
        limit: 15000,
    }];
    // A new handler from the same client sees it.
    assert_eq!(client.soap().last_limit_info(), expected);
    // A response without the header keeps the last value.
    client.soap().get_server_timestamp().await.must();
    assert_eq!(client.soap().last_limit_info(), expected);
}

#[test]
fn parse_limit_info_handles_prefixes_and_ignores_body_mentions() {
    let prefixed = envelope(
        "<sf:LimitInfoHeader><sf:limitInfo><sf:current>1</sf:current><sf:limit>2</sf:limit><sf:type>API REQUESTS</sf:type></sf:limitInfo></sf:LimitInfoHeader>",
        "<x/>",
    );
    assert_eq!(
        parse::parse_limit_info(&prefixed),
        vec![LimitInfo {
            limit_type: "API REQUESTS".into(),
            current: 1,
            limit: 2
        }]
    );
    // One mention in body text, no header: nothing.
    let mention = envelope("", "<r><sf:Name>LimitInfoHeader</sf:Name></r>");
    assert_eq!(parse::parse_limit_info(&mention), Vec::<LimitInfo>::new());
    assert_eq!(
        parse::parse_limit_info("<LimitInfoHeader/>"),
        Vec::<LimitInfo>::new()
    );
    assert_eq!(
        parse::parse_limit_info("no header"),
        Vec::<LimitInfo>::new()
    );
}

proptest::proptest! {
    /// Parent references round-trip through serialization and parsing (the
    /// parser trims values, so generated values have no outer spaces).
    #[test]
    fn prop_parent_reference_round_trips(last in "[A-Za-z]{1,12}", ext in "[!-~]([ -~]{0,14}[!-~])?") {
        let contact = SObject::new("Contact")
            .with_field("LastName", last.clone())
            .with_relationship("Account", SObject::new("Account").with_field("Ext__c", ext.clone()));
        let mut xml = String::new();
        envelope::serialize_sobject_as(&mut xml, "records", &contact);
        let body = format!("<queryResponse><result><done>true</done>{xml}<size>1</size></result></queryResponse>");
        let parsed = parse::parse_query_result(&envelope("", &body)).must();
        let back = &parsed.records[0];
        proptest::prop_assert_eq!(back.get("LastName"), Some(last.as_str()));
        proptest::prop_assert_eq!(back.related("Account").and_then(|a| a.get("Ext__c")), Some(ext.as_str()));
    }
}
