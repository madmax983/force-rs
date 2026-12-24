//! `ForceClient::insert_nested` against a small mock org.

#![cfg(all(feature = "macros", feature = "composite"))]

mod support;

use force::SObject;
use force::api::save::RowOutcome;
use force::types::QueryResult;
use serde::Serialize;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

#[derive(Debug, Clone, Default, Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    id: Option<String>,
    name: String,
    rating: Option<String>,
    #[force(children)]
    contacts: Option<QueryResult<Contact>>,
    #[force(children)]
    cases: QueryResult<Case>,
}

#[derive(Debug, Clone, Default, Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Contact {
    last_name: String,
    #[force(lookup = "ReportsTo.Erp_Id__c")]
    boss: Option<String>,
    #[force(read_only)]
    name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Case {
    subject: String,
    #[force(children)]
    case_comments: QueryResult<CaseComment>,
}

#[derive(Debug, Clone, Default, Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct CaseComment {
    comment_body: String,
}

fn account(name: &str, contacts: &[&str]) -> Account {
    let contact = |name: &&str| Contact {
        last_name: (*name).to_string(),
        ..Contact::default()
    };
    Account {
        name: name.to_string(),
        contacts: Some(contacts.iter().map(contact).collect()),
        ..Account::default()
    }
}

/// Every record of a tree request, parents first.
fn flatten(record: &Value, out: &mut Vec<Value>) {
    out.push(record.clone());
    for field in record.as_object().into_iter().flat_map(|r| r.values()) {
        for child in field["records"].as_array().into_iter().flatten() {
            flatten(child, out);
        }
    }
}

/// Refuses a request that holds a record called `Bad`, and says which.
fn answer(request: &Request) -> ResponseTemplate {
    let body: Value = request.body_json().unwrap_or_default();
    let mut records = Vec::new();
    for record in body["records"].as_array().into_iter().flatten() {
        flatten(record, &mut records);
    }
    assert!(records.len() <= 200, "{} records", records.len());
    let bad = |record: &&Value| record["Name"] == "Bad" || record["LastName"] == "Bad";
    let reference = |record: &Value| record["attributes"]["referenceId"].clone();
    let failed: Vec<_> = records
        .iter()
        .filter(bad)
        .map(|record| {
            json!({ "referenceId": reference(record), "errors": [
                { "statusCode": "VALIDATION", "message": "no", "fields": [] }
            ] })
        })
        .collect();
    if !failed.is_empty() {
        return ResponseTemplate::new(400)
            .set_body_json(json!({ "hasErrors": true, "results": failed }));
    }
    let created: Vec<_> = records
        .iter()
        .enumerate()
        .map(|(n, record)| {
            json!({ "referenceId": reference(record), "id": format!("001000000{n:06}AAA") })
        })
        .collect();
    ResponseTemplate::new(201).set_body_json(json!({ "hasErrors": false, "results": created }))
}

async fn org(respond: impl Fn(&Request) -> ResponseTemplate + Send + Sync + 'static) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/services/data/v68.0/composite/tree/Account"))
        .respond_with(respond)
        .mount(&server)
        .await;
    server
}

async fn bodies(server: &MockServer) -> Vec<Value> {
    let requests = server.received_requests().await.unwrap_or_default();
    let bodies = requests.iter().map(Request::body_json);
    bodies.map(Result::unwrap_or_default).collect()
}

#[tokio::test]
async fn children_go_in_with_their_parent() -> anyhow::Result<()> {
    let server = org(answer).await;
    let client = support::client(&server).await?;
    let mut first = account("Acme", &["Doe", "Roe"]);
    first.id = Some("001000000000009AAA".into());
    if let Some(contacts) = &mut first.contacts {
        contacts.records[1].boss = Some("B-1".into());
        contacts.records[1].name = Some("computed".into());
    }
    let comment = CaseComment {
        comment_body: "Hi".into(),
    };
    first.cases = vec![Case {
        subject: "Help".into(),
        case_comments: vec![comment].into(),
    }]
    .into();
    let accounts = [
        first,
        Account {
            name: "Alone".into(),
            ..Account::default()
        },
    ];

    let report = client.insert_nested(&accounts).await?;
    assert_eq!(
        bodies(&server).await,
        [json!({ "records": [
            {
                "attributes": { "type": "Account", "referenceId": "r0" },
                "Name": "Acme",
                "Contacts": { "records": [
                    { "attributes": { "type": "Contact", "referenceId": "r0n0" }, "LastName": "Doe" },
                    { "attributes": { "type": "Contact", "referenceId": "r0n1" }, "LastName": "Roe",
                      "ReportsTo": { "Erp_Id__c": "B-1" } },
                ] },
                "Cases": { "records": [
                    { "attributes": { "type": "Case", "referenceId": "r0n2" }, "Subject": "Help",
                      "CaseComments": { "records": [
                        { "attributes": { "type": "CaseComment", "referenceId": "r0n3" },
                          "CommentBody": "Hi" },
                      ] } },
                ] },
            },
            { "attributes": { "type": "Account", "referenceId": "r1" }, "Name": "Alone" },
        ] })]
    );
    assert!(report.is_complete());
    assert_eq!(report.created(), 2);
    let paths: Vec<_> = report
        .child_ids(0)
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "Contacts[0]",
            "Contacts[1]",
            "Cases[0]",
            "Cases[0].CaseComments[0]"
        ]
    );
    assert_eq!(report.child_ids(1), []);
    Ok(())
}

#[tokio::test]
async fn a_bad_record_does_not_stop_the_others() -> anyhow::Result<()> {
    let server = org(answer).await;
    let client = support::client(&server).await?;
    let accounts = [
        account("Good", &["Doe"]),
        account("Good", &["Doe", "Bad"]),
        account("Bad", &["Bad"]),
        account("Good", &[]),
    ];
    let report = client.insert_nested(&accounts).await?;
    let failed: Vec<_> = report.failed().map(|f| (f.index, f.message)).collect();
    assert_eq!(
        failed,
        [
            (1, "[VALIDATION] Contacts[1]: no".to_string()),
            (2, "[VALIDATION] no".to_string())
        ]
    );
    assert_eq!(report.created(), 2);
    assert_eq!(report.child_ids(0).len(), 1);
    assert_eq!(bodies(&server).await.len(), 2);
    Ok(())
}

#[tokio::test]
async fn requests_stay_within_200_records() -> anyhow::Result<()> {
    let server = org(answer).await;
    let client = support::client(&server).await?;
    let mut partial = account("Partial", &["Doe"]);
    if let Some(contacts) = &mut partial.contacts {
        contacts.done = false;
    }
    let accounts = [
        account("A", &["Doe"; 120]),
        account("B", &["Doe"; 200]),
        account("C", &["Doe"; 78]),
        account("D", &["Doe"; 199]),
        partial,
    ];
    let report = client.insert_nested(&accounts).await?;
    let sizes: Vec<_> = bodies(&server)
        .await
        .iter()
        .map(|body| body["records"].as_array().map(Vec::len))
        .collect();
    assert_eq!(sizes, [Some(2), Some(1)]);
    let failed: Vec<_> = report.failed().map(|f| (f.index, f.message)).collect();
    assert!(
        matches!(&failed[..], [(1, size), (4, page)]
        if size.contains("201 records") && page.contains("one page")),
        "{failed:?}"
    );
    Ok(())
}

#[tokio::test]
async fn nothing_is_sent_after_a_request_that_fails() -> anyhow::Result<()> {
    for status in [500, 403] {
        let server = org(move |_| ResponseTemplate::new(status)).await;
        let client = support::client(&server).await?;
        let accounts = [account("A", &["Doe"; 150]), account("B", &["Doe"; 150])];
        let report = client.insert_nested(&accounts).await?;
        let [first, second] = report.outcomes() else {
            anyhow::bail!("{report:?}");
        };
        assert_eq!(
            matches!(first, RowOutcome::Unknown(_)),
            status == 500,
            "{first:?}"
        );
        assert_eq!(matches!(first, RowOutcome::NotProcessed(_)), status == 403);
        assert!(matches!(second, RowOutcome::NotProcessed(why) if why.contains("earlier")));
    }
    Ok(())
}

#[tokio::test]
async fn an_answer_that_names_no_record_ends_the_save() -> anyhow::Result<()> {
    let odd = json!({ "hasErrors": true, "results": [] });
    let server = org(move |_| ResponseTemplate::new(400).set_body_json(&odd)).await;
    let client = support::client(&server).await?;
    let report = client
        .insert_nested(&[account("A", &[])])
        .await?
        .outcomes()
        .to_vec();
    assert!(matches!(&report[..], [RowOutcome::NotProcessed(_)]));
    assert_eq!(bodies(&server).await.len(), 1);
    Ok(())
}
