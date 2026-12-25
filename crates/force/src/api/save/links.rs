//! Finds the parents that nested records name by external ID.
//!
//! The sObject Tree API takes only record IDs for a parent: it refuses
//! `"ReportsTo": { "Erp_Id__c": "B-1" }` with `INVALID_FIELD`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::api::RestOperation;
use crate::api::decimal::canonical_number;
use crate::api::escape_soql;
use crate::api::rest::RestHandler;
use crate::api::sobject::{Link, WritableField};
use crate::auth::Authenticator;
use crate::error::{ForceError, Result};
use crate::types::describe::{FieldDescribe, FieldType, SObjectDescribe};
use crate::types::{QueryResult, SalesforceId};

/// The query goes in the URL, where escapes can triple its length.
const MAX_LIST: usize = 4_000;

/// The object that a link is on, and the link's name.
type Key = (&'static str, &'static str);

/// The values of each link in some records.
#[derive(Default)]
pub(super) struct Wanted(BTreeMap<Key, (Link, Vec<Value>)>);

impl Wanted {
    /// Adds the links of one record.
    pub(super) fn add(
        &mut self,
        object: &'static str,
        fields: &[WritableField],
        record: &Map<String, Value>,
    ) {
        for field in fields {
            let value = record.get(field.key()).filter(|value| !value.is_null());
            if let (Some(link), Some(value)) = (field.link(), value) {
                let wanted = self.0.entry((object, field.name()));
                wanted
                    .or_insert_with(|| (link, Vec::new()))
                    .1
                    .push(value.clone());
            }
        }
    }

    /// Reads the record IDs from the org. Without links it sends nothing.
    ///
    /// # Errors
    ///
    /// Returns an error if a request fails, or if a link does not fit the org.
    pub(super) async fn find<A: Authenticator>(self, rest: &RestHandler<A>) -> Result<Links> {
        let mut describes = HashMap::new();
        let mut links = HashMap::new();
        for ((object, name), (link, values)) in self.0 {
            let on = describe(rest, &mut describes, object).await?;
            let Some(through) = on.fields.iter().find(|field| {
                let relationship = field.relationship_name.as_deref();
                relationship.is_some_and(|name| name.eq_ignore_ascii_case(link.relationship))
            }) else {
                return Err(wrong(object, name, "the org has no such relationship"));
            };
            let id_field = through.name.clone();
            let target = match (link.object, through.reference_to.as_slice()) {
                (Some(target), _) => target.to_string(),
                (None, [target]) => target.clone(),
                (None, _) => {
                    let why = "it can lead to several objects; put one in front, as in \
                               `Contact:Who.Erp_Id__c`";
                    return Err(wrong(object, name, why));
                }
            };
            let parent = describe(rest, &mut describes, &target).await?;
            let mut fields = parent.fields.iter();
            let Some(key) = fields.find(|field| field.name.eq_ignore_ascii_case(link.field)) else {
                return Err(wrong(object, name, "the parent has no such field"));
            };
            let ids = read(rest, &target, key, &values).await?;
            let found = Found {
                id_field,
                key: key.clone(),
                ids,
            };
            links.insert((object, name), found);
        }
        Ok(Links(links))
    }
}

/// The parents of one link.
struct Found {
    /// The field that takes the parent's record ID.
    id_field: String,
    key: FieldDescribe,
    ids: HashMap<String, BTreeSet<String>>,
}

/// Record IDs by link and external ID.
pub(super) struct Links(HashMap<Key, Found>);

impl Links {
    /// The field and record ID that link a record on `object` to the parent `value`.
    ///
    /// # Errors
    ///
    /// Returns why there is no single parent.
    pub(super) fn id(
        &self,
        object: &'static str,
        field: &WritableField,
        value: &Value,
    ) -> std::result::Result<(String, String), String> {
        let name = field.name();
        let found = self.0.get(&(object, name));
        let ids = found.and_then(|found| {
            let ids = found.ids.get(&key_form(&found.key, value)?)?;
            Some((found, ids))
        });
        let Some((found, ids)) = ids else {
            return Err(format!("`{name}`: no record has the value {value}"));
        };
        match ids.first() {
            Some(id) if ids.len() == 1 => Ok((found.id_field.clone(), id.clone())),
            _ => Err(format!(
                "`{name}`: {} records have the value {value}",
                ids.len()
            )),
        }
    }
}

fn wrong(object: &str, name: &str, why: &str) -> ForceError {
    ForceError::InvalidInput(format!("lookup `{name}` on {object}: {why}"))
}

async fn describe<'d, A: Authenticator>(
    rest: &RestHandler<A>,
    known: &'d mut HashMap<String, SObjectDescribe>,
    object: &str,
) -> Result<&'d SObjectDescribe> {
    if !known.contains_key(object) {
        known.insert(object.to_string(), rest.describe(object).await?);
    }
    known
        .get(object)
        .ok_or_else(|| ForceError::InvalidInput(format!("no describe for {object}")))
}

/// Reads the IDs of the records whose `key` is one of `values`.
async fn read<A: Authenticator>(
    rest: &RestHandler<A>,
    object: &str,
    key: &FieldDescribe,
    values: &[Value],
) -> Result<HashMap<String, BTreeSet<String>>> {
    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "Id")]
        id: SalesforceId,
        #[serde(flatten)]
        rest: Map<String, Value>,
    }

    let select = if key.name == "Id" {
        "Id".to_string()
    } else {
        format!("Id, {}", key.name)
    };
    let mut ids: HashMap<_, BTreeSet<_>> = HashMap::new();
    for list in lists(key, values) {
        let soql = format!(
            "SELECT {select} FROM {object} WHERE {} IN ({list})",
            key.name
        );
        let mut page: QueryResult<Row> = rest.query(&soql).await?;
        loop {
            for row in page.records {
                let id = row.id.to_18().to_string();
                let form = if key.name == "Id" {
                    Some(id.clone())
                } else {
                    let value = row.rest.get(&key.name);
                    value.and_then(|value| key_form(key, value))
                };
                if let Some(form) = form {
                    ids.entry(form).or_default().insert(id);
                }
            }
            let Some(next) = page.next_records_url.filter(|_| !page.done) else {
                break;
            };
            page = rest.query_more(&next).await?;
        }
    }
    Ok(ids)
}

/// The values as SOQL literals, each once, in lists short enough for one query.
fn lists(key: &FieldDescribe, values: &[Value]) -> Vec<String> {
    let forms: BTreeSet<_> = values
        .iter()
        .filter_map(|value| key_form(key, value))
        .collect();
    let mut lists: Vec<String> = Vec::new();
    for form in forms {
        let literal = if is_number(key) {
            form
        } else {
            format!("'{}'", escape_soql(&form))
        };
        match lists.last_mut() {
            Some(list) if list.len() + literal.len() < MAX_LIST => {
                list.push(',');
                list.push_str(&literal);
            }
            _ => lists.push(literal),
        }
    }
    lists
}

const fn is_number(field: &FieldDescribe) -> bool {
    matches!(
        field.type_,
        FieldType::Int | FieldType::Double | FieldType::Currency | FieldType::Percent
    )
}

/// The form in which equal external IDs are equal strings. `None` if the field cannot
/// hold the value.
fn key_form(field: &FieldDescribe, value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    if is_number(field) {
        canonical_number(&text)
    } else if field.type_ == FieldType::Id {
        Some(SalesforceId::new(text).ok()?.to_18().to_string())
    } else if field.case_sensitive {
        Some(text)
    } else {
        Some(text.to_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::test_utils::mock_describe::MockFieldDescribeBuilder;

    #[test]
    fn values_that_salesforce_treats_as_equal_have_one_form() {
        let mut text = MockFieldDescribeBuilder::new("Key__c", FieldType::String).build();
        text.case_sensitive = false;
        let values = [json!("o'Brien"), json!("O'BRIEN "), json!(7), json!([1])];
        assert_eq!(lists(&text, &values), [r"'7','o\'brien'"]);
        text.case_sensitive = true;
        assert_eq!(lists(&text, &[json!("a"), json!("A")]), ["'A','a'"]);

        let number = MockFieldDescribeBuilder::new("Key__c", FieldType::Double).build();
        let values = [json!("7.0"), json!(7), json!("x"), json!("inf")];
        assert_eq!(lists(&number, &values), ["7"]);
        // `f64` holds both as 9007199254740992.
        let values = [json!(9_007_199_254_740_993_i64), json!("9007199254740992")];
        assert_eq!(
            lists(&number, &values),
            ["9007199254740992,9007199254740993"]
        );

        let id = MockFieldDescribeBuilder::new("Id", FieldType::Id).build();
        let values = [json!("001000000000001"), json!("001000000000001AAA")];
        assert_eq!(lists(&id, &values), ["'001000000000001AAA'"]);
    }

    #[test]
    fn long_lists_are_split() {
        let text = MockFieldDescribeBuilder::new("Key__c", FieldType::String).build();
        let values: Vec<_> = (0..1_000).map(|n| json!(format!("KEY-{n:06}"))).collect();
        let lists = lists(&text, &values);
        assert!(lists.len() > 1 && lists.iter().all(|list| list.len() <= MAX_LIST));
        let count: usize = lists.iter().map(|list| list.split(',').count()).sum();
        assert_eq!(count, values.len());
    }
}

#[cfg(all(test, feature = "macros"))]
mod nested_tests {
    use serde::Serialize;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::*;
    use crate::SObject;
    use crate::api::save::RowOutcome;
    use crate::client::ForceClient;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::mock_describe::{MockFieldDescribeBuilder, MockSObjectDescribeBuilder};
    use crate::test_utils::must::Must;

    #[derive(Default, Serialize, SObject)]
    #[serde(rename_all = "PascalCase")]
    #[force(crate = "crate")]
    struct Contact {
        last_name: String,
        #[force(lookup = "ReportsTo.Erp_Id__c")]
        boss: Option<String>,
        #[force(children)]
        tasks: QueryResult<Task>,
    }

    #[derive(Default, Serialize, SObject)]
    #[serde(rename_all = "PascalCase")]
    #[force(crate = "crate")]
    struct Task {
        subject: String,
        #[force(lookup = "Contact:Who.Erp_Id__c")]
        about: Option<String>,
    }

    fn contact(name: &str, boss: Option<&str>, about: Option<&str>) -> Contact {
        let task = Task {
            subject: "Call".into(),
            about: about.map(str::to_string),
        };
        Contact {
            last_name: name.into(),
            boss: boss.map(str::to_string),
            tasks: vec![task].into(),
        }
    }

    fn reference(name: &str, relationship: &str, to: &[&str]) -> FieldDescribe {
        FieldDescribe {
            relationship_name: Some(relationship.to_string()),
            reference_to: to.iter().map(ToString::to_string).collect(),
            ..MockFieldDescribeBuilder::new(name, FieldType::Reference).build()
        }
    }

    async fn org() -> MockServer {
        let server = MockServer::start().await;
        let mut erp_id = MockFieldDescribeBuilder::new("Erp_Id__c", FieldType::String).build();
        erp_id.case_sensitive = false;
        let objects = [
            MockSObjectDescribeBuilder::new("Contact")
                .field(erp_id)
                .field(reference("ReportsToId", "ReportsTo", &["Contact"])),
            MockSObjectDescribeBuilder::new("Task").field(reference(
                "WhoId",
                "Who",
                &["Contact", "Lead"],
            )),
        ];
        for object in objects {
            let object = object.build();
            Mock::given(method("GET"))
                .and(path(format!(
                    "/services/data/v68.0/sobjects/{}/describe",
                    object.name
                )))
                .respond_with(ResponseTemplate::new(200).set_body_json(object))
                .expect(0..=1)
                .mount(&server)
                .await;
        }
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/composite/tree/Contact"))
            .respond_with(|request: &Request| {
                let body: Value = request.body_json().unwrap_or_default();
                let mut results = Vec::new();
                for root in body["records"].as_array().into_iter().flatten() {
                    results.push(root);
                    results.extend(root["Tasks"]["records"].as_array().into_iter().flatten());
                }
                let results: Vec<_> = results
                    .iter()
                    .map(|record| {
                        json!({ "referenceId": record["attributes"]["referenceId"],
                                "id": "003000000000009AAA" })
                    })
                    .collect();
                ResponseTemplate::new(201)
                    .set_body_json(json!({ "hasErrors": false, "results": results }))
            })
            .mount(&server)
            .await;
        server
    }

    async fn answer(server: &MockServer, list: &str, body: Value) {
        let soql = format!("SELECT Id, Erp_Id__c FROM Contact WHERE Erp_Id__c IN ({list})");
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .and(query_param("q", soql))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(server)
            .await;
    }

    async fn client(server: &MockServer) -> ForceClient<MockAuthenticator> {
        crate::client::builder()
            .authenticate(MockAuthenticator::new("token", &server.uri()))
            .build()
            .await
            .must()
    }

    async fn sent(server: &MockServer) -> Vec<Value> {
        let requests = server.received_requests().await.unwrap_or_default();
        let trees = requests.iter().filter(|r| r.url.path().contains("tree"));
        trees.map(|r| r.body_json().must()).collect()
    }

    #[tokio::test]
    async fn links_are_sent_as_record_ids() {
        let server = org().await;
        let next = "/services/data/v68.0/query/01g-2000";
        let row = |id: &str, key: &str| json!({ "Id": id, "Erp_Id__c": key });
        answer(
            &server,
            "'b-1','b-2','b-9'",
            json!({ "totalSize": 3, "done": false, "nextRecordsUrl": next, "records": [
                row("003000000000001AAA", "B-1"), row("003000000000002AAA", "B-2"),
            ] }),
        )
        .await;
        Mock::given(method("GET"))
            .and(path(next))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({ "totalSize": 3, "done": true, "records": [
                    row("003000000000003AAA", "B-2"),
                ] }),
            ))
            .mount(&server)
            .await;
        answer(
            &server,
            "'b-1','b-8'",
            json!({ "totalSize": 1, "done": true, "records": [row("003000000000001AAA", "B-1")] }),
        )
        .await;

        let contacts = [
            contact("Good", Some("b-1"), Some("B-1")),
            contact("Twice", Some("B-2"), None),
            contact("Missing", Some("B-9"), None),
            contact("Child", None, Some("B-8")),
        ];
        let client = client(&server).await;
        let report = client.insert_nested(&contacts).await.must();
        assert_eq!(
            sent(&server).await,
            [json!({ "records": [{
                "attributes": { "type": "Contact", "referenceId": "r0" },
                "LastName": "Good",
                "ReportsToId": "003000000000001AAA",
                "Tasks": { "records": [{
                    "attributes": { "type": "Task", "referenceId": "r0n0" },
                    "Subject": "Call",
                    "WhoId": "003000000000001AAA",
                }] },
            }] })]
        );
        assert!(matches!(report.outcomes()[0], RowOutcome::Created(_)));
        let failed: Vec<_> = report.failed().map(|f| f.message).collect();
        for (message, part) in failed.iter().zip([
            "`ReportsTo.Erp_Id__c`: 2 records have the value \"B-2\"",
            "`ReportsTo.Erp_Id__c`: no record has the value \"B-9\"",
            "Tasks[0].`Contact:Who.Erp_Id__c`: no record has the value \"B-8\"",
        ]) {
            assert!(message.contains(part), "{message}");
        }
        assert_eq!(failed.len(), 3);
    }

    #[tokio::test]
    async fn nothing_is_read_without_links() {
        let server = org().await;
        let client = client(&server).await;
        let contacts = [contact("Good", None, None)];
        let report = client.insert_nested(&contacts).await.must();
        assert!(report.is_complete());
        assert_eq!(server.received_requests().await.must().len(), 1);
    }

    #[tokio::test]
    async fn a_link_that_does_not_fit_the_org_is_an_error() {
        #[derive(Serialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(crate = "crate", object = "Task")]
        struct Ambiguous {
            id: Option<String>,
            #[force(lookup = "Who.Erp_Id__c")]
            about: Option<String>,
        }
        #[derive(Serialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(crate = "crate", object = "Contact")]
        struct NoRelationship {
            id: Option<String>,
            #[force(lookup = "Boss__r.Erp_Id__c")]
            boss: Option<String>,
        }
        #[derive(Serialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(crate = "crate", object = "Contact")]
        struct NoField {
            id: Option<String>,
            #[force(lookup = "ReportsTo.Other__c")]
            boss: Option<String>,
        }

        async fn problem<T: SObject + Serialize + Sync>(record: T) -> String {
            let server = org().await;
            let records = [record];
            let report = client(&server).await.insert_nested(&records).await;
            assert_eq!(sent(&server).await, [json!(null); 0]);
            report.err().must().to_string()
        }

        let (id, value) = (None, Some("B-1".to_string()));
        let error = problem(Ambiguous { id, about: value }).await;
        assert!(error.contains("several objects"), "{error}");
        let (id, boss) = (None, Some("B-1".to_string()));
        let error = problem(NoRelationship { id, boss }).await;
        assert!(error.contains("no such relationship"), "{error}");
        let (id, boss) = (None, Some("B-1".to_string()));
        let error = problem(NoField { id, boss }).await;
        assert!(error.contains("no such field"), "{error}");
    }
}
