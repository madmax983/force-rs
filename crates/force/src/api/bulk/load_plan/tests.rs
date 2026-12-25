//! Plans, loads and undoes against a small org that keeps its records in memory.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::*;
use crate::api::bulk::sender;
use crate::api::save::RowOutcome;
use crate::api::sobject::WritableField;
use crate::client::{ForceClient, builder};
use crate::test_utils::mock_auth::MockAuthenticator;
use crate::test_utils::mock_describe::{MockFieldDescribeBuilder, MockSObjectDescribeBuilder};
use crate::test_utils::must::Must;
use crate::types::describe::{FieldDescribe, FieldType, PicklistValue};

const ACME: &str = "001000000000001AAA";
const GLOBEX: &str = "001000000000002AAA";

type Row = BTreeMap<String, String>;

#[derive(Default)]
struct Org {
    records: BTreeMap<String, Row>,
    jobs: HashMap<String, Job>,
    /// Every uploaded CSV, with its operation.
    uploads: Vec<(String, String)>,
    queries: Vec<String>,
    /// The error of each record that Salesforce refuses, by name.
    refuse_name: HashMap<String, String>,
    /// Fails jobs with this operation.
    fail_operation: Option<&'static str>,
    /// Answers 400 to requests whose method and path contain these.
    break_request: Option<(&'static str, &'static str)>,
    /// The value that a new record gets for a missing `Rating`.
    default_rating: Option<&'static str>,
    next_id: usize,
}

#[derive(Default)]
struct Job {
    operation: String,
    state: String,
    csv: String,
    successful: Vec<Vec<String>>,
    failed: Vec<Vec<String>>,
}

#[derive(Clone, Default)]
struct FakeOrg(Arc<Mutex<Org>>);

impl FakeOrg {
    fn lock(&self) -> MutexGuard<'_, Org> {
        self.0.lock().must()
    }

    fn with(records: &[(&str, &[(&str, &str)])]) -> Self {
        let org = Self::default();
        for (id, values) in records {
            let mut row: Row = values
                .iter()
                .map(|(field, value)| ((*field).to_string(), (*value).to_string()))
                .collect();
            row.insert("Id".to_string(), (*id).to_string());
            org.lock().records.insert((*id).to_string(), row);
        }
        org
    }

    fn value(&self, id: &str, field: &str) -> Option<String> {
        self.lock().records.get(id)?.get(field).cloned()
    }

    fn operations(&self) -> Vec<String> {
        let uploads = &self.lock().uploads;
        uploads.iter().map(|(name, _)| name.clone()).collect()
    }

    async fn client(&self) -> (MockServer, ForceClient<MockAuthenticator>) {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(self.clone())
            .mount(&server)
            .await;
        let auth = MockAuthenticator::new("token", &server.uri());
        let client = builder().authenticate(auth).build().await.must();
        (server, client)
    }
}

fn picklist(value: &str) -> PicklistValue {
    serde_json::from_value(json!({
        "active": true, "defaultValue": false, "label": value, "value": value
    }))
    .must()
}

fn fields() -> Vec<FieldDescribe> {
    let field = MockFieldDescribeBuilder::new;
    let mut key = field("Erp_Id__c", FieldType::String).length(20).build();
    key.external_id = true;
    let mut rating = field("Rating", FieldType::Picklist)
        .picklist_values(vec![picklist("Hot"), picklist("Cold")])
        .build();
    rating.restricted_picklist = true;
    vec![
        field("Id", FieldType::Id)
            .nillable(false)
            .createable(false)
            .updateable(false)
            .build(),
        key,
        field("Name", FieldType::String)
            .nillable(false)
            .length(40)
            .build(),
        rating,
        field("Revenue", FieldType::Currency).build(),
        field("Created", FieldType::Datetime)
            .createable(false)
            .updateable(false)
            .build(),
        field("Parent__c", FieldType::Reference)
            .updateable(false)
            .build(),
        field("Address", FieldType::Address).build(),
    ]
}

fn job_json(id: &str, operation: &str, state: &str) -> Value {
    json!({
        "id": id, "operation": operation, "object": "Account", "state": state,
        "createdDate": "2026-01-01T00:00:00.000Z", "createdById": "005000000000001AAA",
        "errorMessage": if state == "Failed" { Value::from("InvalidBatch") } else { Value::Null },
    })
}

fn to_csv(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer.write_record(headers).must();
    for row in rows {
        writer.write_record(row).must();
    }
    String::from_utf8(writer.into_inner().must()).must()
}

impl Org {
    fn answer(&mut self, request: &Request) -> ResponseTemplate {
        let path = request.url.path().to_string();
        let method = request.method.to_string();
        if let Some((broken_method, broken_path)) = self.break_request
            && method == broken_method
            && path.contains(broken_path)
        {
            return ResponseTemplate::new(400)
                .set_body_json(json!([{ "errorCode": "BROKEN", "message": "broken" }]));
        }
        let ok = |body: Value| ResponseTemplate::new(200).set_body_json(body);
        let text = |body: String| ResponseTemplate::new(200).set_body_raw(body, "text/csv");
        let parts: Vec<&str> = path.split('/').skip(4).collect();
        match (method.as_str(), parts.as_slice()) {
            ("GET", ["sobjects", "Account", "describe"]) => {
                let describe = fields().into_iter().fold(
                    MockSObjectDescribeBuilder::new("Account"),
                    |object, field| object.field(field),
                );
                ok(serde_json::to_value(describe.build()).must())
            }
            ("POST", ["jobs", kind]) => {
                let body: Value = request.body_json().must();
                self.next_id += 1;
                let id = format!("7500000000{:05}AAA", self.next_id);
                let operation = body["operation"].as_str().must().to_string();
                if *kind == "query" {
                    self.queries.push(body["query"].as_str().must().to_string());
                }
                let mut job = Job {
                    state: "Open".to_string(),
                    operation: operation.clone(),
                    ..Job::default()
                };
                if *kind == "query" {
                    job.state = "JobComplete".to_string();
                    job.csv = self.query(self.queries.last().must());
                }
                let answer = job_json(&id, &operation, &job.state);
                self.jobs.insert(id, job);
                ok(answer)
            }
            ("GET", ["jobs", _, id]) => {
                let job = &self.jobs[*id];
                ok(job_json(id, &job.operation, &job.state))
            }
            ("GET", ["jobs", "query", id, "results"]) => text(self.jobs[*id].csv.clone()),
            ("PUT", ["jobs", "ingest", id, "batches"]) => {
                let body = String::from_utf8(request.body.clone()).must();
                let job = self.jobs.get_mut(*id).must();
                job.csv.clone_from(&body);
                self.uploads.push((job.operation.clone(), body));
                ResponseTemplate::new(201)
            }
            ("PATCH", ["jobs", "ingest", id]) => {
                let body: Value = request.body_json().must();
                let mut job = self.jobs.remove(*id).must();
                job.state = body["state"].as_str().must().to_string();
                if job.state == "UploadComplete" {
                    self.run(&mut job);
                }
                let answer = job_json(id, &job.operation, "UploadComplete");
                self.jobs.insert((*id).to_string(), job);
                ok(answer)
            }
            ("GET", ["jobs", "ingest", id, kind]) => {
                let job = &self.jobs[*id];
                let mut reader = csv::Reader::from_reader(job.csv.as_bytes());
                let columns = reader.headers().must().clone();
                let (extra, rows) = if *kind == "successfulResults" {
                    (["sf__Id", "sf__Created"], &job.successful)
                } else {
                    (["sf__Id", "sf__Error"], &job.failed)
                };
                let headers: Vec<&str> = extra.into_iter().chain(&columns).collect();
                // Salesforce does not promise the order.
                let rows: Vec<_> = rows.iter().rev().cloned().collect();
                text(to_csv(&headers, &rows))
            }
            _ => ResponseTemplate::new(404),
        }
    }

    fn query(&self, soql: &str) -> String {
        let (select, rest) = soql.split_once(" FROM Account WHERE ").must();
        let columns: Vec<&str> = select.trim_start_matches("SELECT ").split(", ").collect();
        let (key, list) = rest.split_once(" IN (").must();
        let list = list.trim_end_matches(')').to_lowercase();
        let keys: Vec<&str> = list.split(',').map(|key| key.trim_matches('\'')).collect();
        let rows: Vec<Vec<String>> = self
            .records
            .values()
            .filter(|row| {
                let value = row.get(key).map(|value| value.to_lowercase());
                value.is_some_and(|value| keys.contains(&value.as_str()))
            })
            .map(|row| {
                let cell = |column: &&str| row.get(*column).cloned().unwrap_or_default();
                columns.iter().map(cell).collect()
            })
            .collect();
        to_csv(&columns, &rows)
    }

    fn run(&mut self, job: &mut Job) {
        if self.fail_operation == Some(job.operation.as_str()) {
            job.state = "Failed".to_string();
            return;
        }
        job.state = "JobComplete".to_string();
        let mut reader = csv::Reader::from_reader(job.csv.as_bytes());
        let columns = reader.headers().must().clone();
        for cells in reader.records() {
            let cells = cells.must();
            let row: Row = columns
                .iter()
                .zip(&cells)
                .map(|(column, cell)| (column.to_string(), cell.to_string()))
                .collect();
            let name = row.get("Name").cloned().unwrap_or_default();
            let echoed = cells.iter().map(str::to_string);
            if let Some(error) = self.refuse_name.get(&name) {
                let result = [String::new(), error.clone()];
                job.failed.push(result.into_iter().chain(echoed).collect());
                continue;
            }
            let id = row.get("Id").cloned().unwrap_or_else(|| {
                self.next_id += 1;
                format!("0010000001{:05}AAA", self.next_id)
            });
            if job.operation == "delete" {
                self.records.remove(&id);
            } else {
                let record = self.records.entry(id.clone()).or_default();
                record.insert("Id".to_string(), id.clone());
                if job.operation == "insert"
                    && let Some(rating) = self.default_rating
                {
                    record.insert("Rating".to_string(), rating.to_string());
                }
                for (field, value) in row {
                    match value.as_str() {
                        "" => {}
                        "#N/A" => drop(record.remove(&field)),
                        _ => drop(record.insert(field, value)),
                    }
                }
            }
            let created = (job.operation == "insert").to_string();
            let result = [id, created];
            job.successful
                .push(result.into_iter().chain(echoed).collect());
        }
    }
}

impl Respond for FakeOrg {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.lock().answer(request)
    }
}

fn two_accounts() -> FakeOrg {
    FakeOrg::with(&[
        (
            ACME,
            &[
                ("Erp_Id__c", "A-1"),
                ("Name", "Acme"),
                ("Rating", "Cold"),
                ("Revenue", "1500.0"),
            ],
        ),
        (
            GLOBEX,
            &[
                ("Erp_Id__c", "A-2"),
                ("Name", "Globex"),
                ("Revenue", "20.0"),
            ],
        ),
    ])
}

fn quick() -> BulkPollPolicy {
    BulkPollPolicy::new(2, Duration::from_millis(1), Duration::from_millis(1))
}

fn erp() -> LoadKey {
    LoadKey::external_id("Erp_Id__c")
}

fn id(text: &str) -> SalesforceId {
    SalesforceId::new(text).must()
}

fn change(field: &str, old: Option<&str>, new: Option<&str>) -> FieldChange {
    FieldChange {
        field: field.to_string(),
        old: old.map(str::to_string),
        new: new.map(str::to_string),
    }
}

/// One new account, one changed and one the same.
fn mixed_rows() -> [Value; 3] {
    [
        json!({ "Erp_Id__c": "A-3", "Name": "Initech", "Rating": "Hot", "Revenue": 7 }),
        json!({ "Erp_Id__c": "A-1", "Name": "Acme", "Rating": null, "Revenue": 1600 }),
        json!({ "Erp_Id__c": "A-2", "name": "Globex", "Rating": "", "Revenue": 20 }),
    ]
}

#[tokio::test]
async fn a_plan_shows_each_change_and_writes_nothing() {
    let org = two_accounts();
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let plan = bulk
        .load_plan("Account", erp())
        .compare(&mixed_rows())
        .await
        .must();

    assert_eq!(
        (plan.creates(), plan.updates(), plan.unchanged()),
        (1, 1, 1)
    );
    assert_eq!(
        plan.rows()[1],
        RowPlan::Update {
            id: id(ACME),
            changes: vec![change("Revenue", Some("1500.0"), Some("1600"))],
        }
    );
    assert_eq!(plan.rows()[2], RowPlan::Unchanged { id: id(GLOBEX) });
    assert_eq!(
        plan.to_string(),
        "Account: 1 to create, 1 to update, 1 unchanged, 0 invalid\n\
         \x20 + row 0: Erp_Id__c=A-3\n\
         \x20 ~ row 1: 001000000000001AAA\n\
         \x20     Revenue: \"1500.0\" -> \"1600\""
    );
    assert_eq!(org.operations(), [""; 0]);
}

#[tokio::test]
async fn apply_sends_only_the_changes_and_reports_each_row() {
    let org = two_accounts();
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let plan = bulk
        .load_plan("Account", erp())
        .clear_when_null(["rating"])
        .compare(&mixed_rows())
        .await
        .must();
    let report = plan.apply().await.must();

    assert_eq!((report.created(), report.updated()), (1, 1));
    assert_eq!(report.failed().count(), 0);
    let [
        RowOutcome::Created(new),
        RowOutcome::Updated(acme),
        RowOutcome::Unchanged(globex),
    ] = report.outcomes()
    else {
        panic!("{:?}", report.outcomes());
    };
    assert_eq!((acme.as_str(), globex.as_str()), (ACME, GLOBEX));
    assert_eq!(org.value(new.as_str(), "Name").must(), "Initech");
    assert_eq!(org.value(ACME, "Rating"), None);
    assert_eq!(
        org.lock().uploads,
        [
            (
                "update".to_string(),
                format!("Id,Rating,Revenue\n{ACME},#N/A,1600\n")
            ),
            (
                "insert".to_string(),
                "Erp_Id__c,Name,Rating,Revenue\nA-3,Initech,Hot,7\n".to_string()
            ),
        ]
    );
}

#[tokio::test]
async fn a_new_record_with_a_default_can_be_blank() {
    let org = two_accounts();
    org.lock().default_rating = Some("Hot");
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let plan = || bulk.load_plan("Account", erp()).clear_when_null(["Rating"]);
    let rows = [json!({ "Erp_Id__c": "A-3", "Name": "Initech", "Rating": null })];
    let report = plan().compare(&rows).await.must().apply().await.must();
    let RowOutcome::Created(new) = &report.outcomes()[0] else {
        panic!("{:?}", report.outcomes());
    };
    assert_eq!(org.value(new.as_str(), "Rating"), None);
    assert_eq!(plan().compare(&rows).await.must().unchanged(), 1);

    let undone = bulk.undo_load(&report.undo_log()).await.must();
    assert_eq!(undone[0].1, UndoOutcome::Deleted);
}

#[tokio::test]
async fn loading_the_same_rows_twice_sends_nothing_the_second_time() {
    let org = two_accounts();
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let plan = || bulk.load_plan("Account", erp()).clear_when_null(["Rating"]);
    let rows = mixed_rows();
    let first = plan().compare(&rows).await.must().apply().await.must();
    assert_eq!(first.failed().count(), 0);

    let again = plan().compare(&rows).await.must();
    assert_eq!(again.unchanged(), 3);
    let _ = again.apply().await.must();
    assert_eq!(org.operations(), ["update", "insert"]);
}

#[tokio::test]
async fn undo_puts_the_org_back() {
    let org = two_accounts();
    let before = org.lock().records.clone();
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let plan = bulk
        .load_plan("Account", erp())
        .clear_when_null(["Rating"])
        .compare(&mixed_rows())
        .await
        .must();
    let report = plan.apply().await.must();
    assert_ne!(org.lock().records, before);

    // The log survives a round trip through a file.
    let saved = serde_json::to_string(&report.undo_log()).must();
    let log: UndoLog = serde_json::from_str(&saved).must();
    let outcomes = bulk.undo_load(&log).await.must();
    let outcomes: Vec<_> = outcomes.into_iter().map(|(_, outcome)| outcome).collect();
    assert_eq!(outcomes, [UndoOutcome::Restored, UndoOutcome::Deleted]);
    assert_eq!(org.lock().records, before);

    let outcomes = bulk.undo_load(&log).await.must();
    let outcomes: Vec<_> = outcomes.into_iter().map(|(_, outcome)| outcome).collect();
    assert_eq!(
        outcomes,
        [UndoOutcome::AlreadyRestored, UndoOutcome::RecordGone]
    );
}

#[tokio::test]
async fn undo_leaves_records_that_changed_after_the_load() {
    let org = two_accounts();
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let plan = bulk
        .load_plan("Account", erp())
        .compare(&mixed_rows())
        .await
        .must();
    let report = plan.apply().await.must();
    let RowOutcome::Created(new) = &report.outcomes()[0] else {
        panic!("{:?}", report.outcomes());
    };
    for record in org.lock().records.values_mut() {
        record.insert("Revenue".to_string(), "99.0".to_string());
    }

    let outcomes = bulk.undo_load(&report.undo_log()).await.must();
    let changed = || UndoOutcome::ChangedSince(vec!["Revenue".to_string()]);
    assert_eq!(outcomes, [(id(ACME), changed()), (new.clone(), changed())]);
    assert_eq!(org.operations(), ["update", "insert"]);
}

#[tokio::test]
async fn undo_of_nothing_sends_nothing() {
    let (server, client) = FakeOrg::default().client().await;
    let log = UndoLog::new("Account".to_string());
    assert_eq!(client.bulk().undo_load(&log).await.must().len(), 0);
    assert_eq!(server.received_requests().await.must().len(), 0);
}

#[tokio::test]
async fn undo_does_not_clear_a_field_that_held_the_clear_marker() {
    let org = FakeOrg::with(&[(ACME, &[("Erp_Id__c", "A-1"), ("Name", "New")])]);
    let (_server, client) = org.client().await;
    let mut log = UndoLog::new("Account".to_string());
    log.updated(id(ACME), vec![change("Name", Some("#N/A"), Some("New"))]);
    let outcomes = client.bulk().undo_load(&log).await.must();
    assert!(matches!(outcomes[0].1, UndoOutcome::Failed(_)));
    assert_eq!(org.value(ACME, "Name").must(), "New");
}

#[tokio::test]
async fn an_undo_log_with_an_unknown_field_is_refused() {
    let (_server, client) = two_accounts().client().await;
    let mut log = UndoLog::new("Account".to_string());
    log.updated(id(ACME), vec![change("Nope", None, Some("1"))]);
    let error = client.bulk().undo_load(&log).await.err().must();
    assert!(error.to_string().contains("no field `Nope`"), "{error}");
}

#[tokio::test]
async fn bad_rows_say_what_is_wrong() {
    let org = two_accounts();
    org.lock().records.insert(
        "001000000000009AAA".to_string(),
        Row::from([
            ("Id".to_string(), "001000000000009AAA".to_string()),
            ("Erp_Id__c".to_string(), "A-2".to_string()),
        ]),
    );
    let (_server, client) = org.client().await;
    let long = "x".repeat(41);
    let rows = [
        json!({ "Name": "No key" }),
        json!({ "Erp_Id__c": "B-1", "Name": "Twice" }),
        json!({ "Erp_Id__c": "b-1", "Name": "Twice" }),
        json!({ "Erp_Id__c": "A-2", "Name": "Two records" }),
        json!({ "Erp_Id__c": "B-2", "Nme": "Typo" }),
        json!({ "Erp_Id__c": "B-3", "Name": "a", "NAME": "b" }),
        json!({ "Erp_Id__c": "B-4", "Name": "Bad values", "Rating": "Warm", "Revenue": "lots" }),
        json!({ "Erp_Id__c": "B-5", "Name": long }),
        json!({ "Erp_Id__c": "B-6", "Name": "#N/A" }),
        json!({ "Erp_Id__c": "B-7", "Name": "Read-only", "Created": "2026-01-01T00:00:00Z" }),
        json!({ "Erp_Id__c": "A-1", "Parent__c": GLOBEX, "Name": null }),
        json!({ "Erp_Id__c": "B-8", "Name": "Compound", "Address": { "city": "Oslo" } }),
    ];
    let bulk = client.bulk();
    let plan = bulk
        .load_plan("Account", erp())
        .clear_when_null(["Name"])
        .compare(&rows)
        .await
        .must();
    let problems: Vec<String> = plan
        .invalid()
        .map(|(index, problems)| {
            let problems: Vec<_> = problems.iter().map(ToString::to_string).collect();
            format!("{index}: {}", problems.join("; "))
        })
        .collect();
    assert_eq!(
        problems,
        [
            "0: the key is empty",
            "1: another row has the same key",
            "2: another row has the same key",
            "3: the key matches 2 records",
            "4: Nme: no such field; Name: required on a new record",
            "5: Name: given twice",
            "6: Rating: `Warm` is not in the picklist; Revenue: expected a number",
            "7: Name: 41 characters, and the limit is 40",
            "8: Name: Salesforce would read `#N/A` as a request to clear the field",
            "9: Created: cannot be set on a new record",
            "10: Name: cannot be cleared; Parent__c: cannot be updated",
            "11: Address: Bulk API 2.0 cannot load this type of field",
        ]
    );
    let error = plan.apply().await.err().must();
    assert!(error.to_string().contains("12 invalid row(s)"), "{error}");
    assert_eq!(org.operations(), [""; 0]);
}

#[tokio::test]
async fn skip_invalid_loads_the_rest() {
    let org = two_accounts();
    let (_server, client) = org.client().await;
    let rows = [
        json!({ "Erp_Id__c": "A-1", "Revenue": "lots" }),
        json!({ "Erp_Id__c": "A-2", "Revenue": 21 }),
    ];
    let bulk = client.bulk();
    let plan = bulk
        .load_plan("Account", erp())
        .skip_invalid()
        .compare(&rows)
        .await
        .must();
    let report = plan.apply().await.must();
    assert_eq!(
        report.outcomes(),
        [RowOutcome::Invalid, RowOutcome::Updated(id(GLOBEX))]
    );
}

#[tokio::test]
async fn a_plan_over_its_limits_is_refused() {
    let org = two_accounts();
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let plan = bulk
        .load_plan("Account", erp())
        .max_creates(1)
        .max_updates(0)
        .compare(&mixed_rows())
        .await
        .must();
    let shown = plan.to_string();
    let reason = "it would update 1 records; the limit is 0";
    assert!(shown.ends_with(reason), "{shown}");
    let error = plan.apply().await.err().must();
    assert!(error.to_string().ends_with(reason), "{error}");

    let plan = bulk
        .load_plan("Account", erp())
        .max_creates(0)
        .compare(&mixed_rows())
        .await
        .must();
    assert!(plan.refusal().must().contains("create 1 records"));
    assert_eq!(org.operations(), [""; 0]);
}

#[tokio::test]
async fn a_long_plan_shows_its_first_rows() {
    let (_server, client) = two_accounts().client().await;
    let long = "é".repeat(35);
    let rows: Vec<Value> = (0..25)
        .map(|n| json!({ "Erp_Id__c": format!("N-{n}"), "Name": long, "Revenue": "x" }))
        .chain([json!({ "Erp_Id__c": "A-1", "Name": "z".repeat(70) })])
        .collect();
    let bulk = client.bulk();
    let plan = bulk.load_plan("Account", erp()).compare(&rows).await.must();
    let shown = plan.to_string();
    assert!(shown.contains("... and 6 more"), "{shown}");
    assert_eq!(
        format!("{}", Shown(Some(&"z".repeat(70)))),
        format!("\"{}\"...", "z".repeat(60))
    );
    assert_eq!(Shown(None).to_string(), "(blank)");
}

#[tokio::test]
async fn load_by_id_updates_and_never_creates() {
    let org = two_accounts();
    let (_server, client) = org.client().await;
    let rows = [
        // The 15-character form of the same ID.
        json!({ "Id": &ACME[..15], "Name": "Acme 2" }),
        json!({ "Id": "001000000000008AAA", "Name": "Nobody" }),
    ];
    let bulk = client.bulk();
    let plan = bulk
        .load_plan("Account", LoadKey::id())
        .skip_invalid()
        .compare(&rows)
        .await
        .must();
    assert_eq!(
        plan.rows()[1],
        RowPlan::Invalid(vec![RowProblem::RecordNotFound])
    );
    let report = plan.apply().await.must();
    assert_eq!(report.updated(), 1);
    assert_eq!(org.value(ACME, "Name").must(), "Acme 2");
}

#[tokio::test]
async fn a_refused_row_is_reported_by_its_index() {
    let org = two_accounts();
    org.lock()
        .refuse_name
        .insert("Bad".to_string(), "VALIDATION:no".to_string());
    let (_server, client) = org.client().await;
    let rows = [
        json!({ "Erp_Id__c": "A-3", "Name": "Good" }),
        json!({ "Erp_Id__c": "A-4", "Name": "Bad" }),
        json!({ "Erp_Id__c": "A-1", "Name": "Bad" }),
    ];
    let bulk = client.bulk();
    let plan = bulk.load_plan("Account", erp()).compare(&rows).await.must();
    let report = plan.apply().await.must();
    let failed: Vec<_> = report.failed().collect();
    assert_eq!(
        failed,
        [(1, "[VALIDATION] no".into()), (2, "[VALIDATION] no".into())]
    );
    assert_eq!(report.created(), 1);

    let undone = bulk.undo_load(&report.undo_log()).await.must();
    assert_eq!(undone.len(), 1);
}

async fn apply_with(org: &FakeOrg) -> LoadReport {
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let plan = bulk
        .load_plan("Account", erp())
        .poll_policy(quick())
        .compare(&mixed_rows())
        .await
        .must();
    plan.apply().await.must()
}

#[tokio::test]
async fn a_failed_job_keeps_the_results_of_the_finished_one() {
    let org = two_accounts();
    org.lock().fail_operation = Some("insert");
    let report = apply_with(&org).await;
    assert!(
        matches!(&report.outcomes()[0], RowOutcome::NotProcessed(why) if why.contains("InvalidBatch"))
    );
    assert_eq!(report.outcomes()[1], RowOutcome::Updated(id(ACME)));
}

#[tokio::test]
async fn nothing_is_sent_after_a_failed_job() {
    let org = two_accounts();
    org.lock().fail_operation = Some("update");
    let report = apply_with(&org).await;
    assert!(
        matches!(&report.outcomes()[0], RowOutcome::NotProcessed(why) if why.contains("earlier job"))
    );
    assert!(matches!(&report.outcomes()[1], RowOutcome::NotProcessed(_)));
    assert_eq!(org.operations(), ["update"]);
}

#[tokio::test]
async fn unreadable_results_are_unknown_and_can_be_undone() {
    let org = two_accounts();
    org.lock().break_request = Some(("GET", "Results"));
    let report = apply_with(&org).await;
    assert!(matches!(&report.outcomes()[0], RowOutcome::Unknown(_)));
    assert!(matches!(&report.outcomes()[1], RowOutcome::Unknown(_)));

    org.lock().break_request = None;
    let (_server, client) = org.client().await;
    let undone = client.bulk().undo_load(&report.undo_log()).await.must();
    assert_eq!(undone, [(id(ACME), UndoOutcome::Restored)]);
    assert_eq!(org.value(ACME, "Revenue").must(), "1500.0");
}

#[tokio::test]
async fn one_unreadable_result_file_does_not_hide_the_other() {
    let org = two_accounts();
    org.lock().break_request = Some(("GET", "failedResults"));
    let report = apply_with(&org).await;
    assert!(matches!(&report.outcomes()[0], RowOutcome::Created(_)));
    assert_eq!(report.outcomes()[1], RowOutcome::Updated(id(ACME)));

    let org = two_accounts();
    org.lock().break_request = Some(("GET", "successfulResults"));
    org.lock()
        .refuse_name
        .insert("Initech".to_string(), "VALIDATION:no".to_string());
    let report = apply_with(&org).await;
    assert_eq!(
        report.outcomes()[0],
        RowOutcome::Failed(crate::error::ApiError::new("no", "VALIDATION"))
    );
    assert!(matches!(&report.outcomes()[1], RowOutcome::Unknown(_)));
}

#[tokio::test]
async fn a_job_that_never_started_is_not_processed() {
    for broken in [("PUT", "batches"), ("PATCH", "ingest"), ("POST", "ingest")] {
        let org = two_accounts();
        org.lock().break_request = Some(broken);
        let report = apply_with(&org).await;
        assert!(
            matches!(&report.outcomes()[1], RowOutcome::NotProcessed(why) if why.contains("broken")),
            "{broken:?}: {:?}",
            report.outcomes()
        );
        assert_eq!(org.value(ACME, "Revenue").must(), "1500.0");
    }
}

#[tokio::test]
async fn a_job_whose_status_is_unreadable_is_unknown() {
    let org = two_accounts();
    org.lock().break_request = Some(("GET", "jobs/ingest"));
    let report = apply_with(&org).await;
    assert!(matches!(&report.outcomes()[1], RowOutcome::Unknown(_)));
    assert!(matches!(&report.outcomes()[0], RowOutcome::NotProcessed(_)));
}

#[tokio::test]
async fn a_large_load_is_split_into_files() {
    let org = two_accounts();
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let mut batch = sender::Batch::new(Some("Erp_Id__c"));
    let keys = ["N-0", "N-1", "N-2"];
    for (index, key) in keys.iter().enumerate() {
        batch.push(index, Some(key), std::iter::once(("Name", Some("Same"))));
    }
    let mut sender = sender::Sender::new(&bulk, "Account", quick());
    // The header is 15 bytes and each row 9.
    sender.max_upload_bytes = 33;
    let sent = sender.send(super::super::JobOperation::Insert, batch).await;
    assert_eq!(sent.len(), 3);
    assert!(
        sent.iter()
            .all(|(_, sent)| matches!(sent, RowOutcome::Created(_)))
    );
    let uploads = &org.lock().uploads;
    assert_eq!(uploads[0].1, "Erp_Id__c,Name\nN-0,Same\nN-1,Same\n");
    assert_eq!(uploads[1].1, "Erp_Id__c,Name\nN-2,Same\n");
}

#[tokio::test]
async fn unusable_settings_are_refused() {
    let (_server, client) = two_accounts().client().await;
    let bulk = client.bulk();
    let row = [json!({ "Erp_Id__c": "A-1" })];
    let plan = |key: &str| bulk.load_plan("Account", LoadKey::external_id(key));
    for (builder, message) in [
        (plan("Nope"), "Account has no field `Nope`"),
        (plan("Name"), "`Name` is not an external ID field"),
        (
            plan("Erp_Id__c").clear_when_null(["Nope"]),
            "Account has no field `Nope`",
        ),
        (
            plan("Erp_Id__c").clear_when_null(["erp_id__c"]),
            "`Erp_Id__c` is the key",
        ),
    ] {
        let error = builder.compare(&row).await.err().must().to_string();
        assert!(error.contains(message), "{error}");
    }
    let error = plan("Erp_Id__c").compare(&["text"]).await.err().must();
    assert!(error.to_string().contains("JSON object"), "{error}");
}

#[tokio::test]
async fn no_rows_make_an_empty_plan() {
    let org = two_accounts();
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let plan = bulk
        .load_plan("Account", erp())
        .compare::<Value>(&[])
        .await
        .must();
    assert_eq!(plan.apply().await.must().outcomes(), []);
    assert_eq!(org.lock().queries, [""; 0]);
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Account {
    #[serde(rename = "record_id")]
    id: Option<String>,
    #[serde(rename = "Erp_Id__c")]
    erp_id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rating: Option<String>,
    /// Not writable, so it must not reach the plan.
    owner: Value,
}

impl SObject for Account {
    const NAME: &'static str = "Account";

    fn push_fields(_: &str, _: &mut Vec<String>) {}

    fn push_writable(out: &mut Vec<WritableField>) {
        out.push(WritableField::new("Erp_Id__c", "Erp_Id__c"));
        out.push(WritableField::new("Name", "Name"));
        out.push(WritableField::new("Rating", "Rating"));
    }

    fn id_key() -> Option<&'static str> {
        Some("record_id")
    }
}

#[tokio::test]
async fn derived_records_load_their_writable_fields() {
    let org = two_accounts();
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let account = Account {
        id: Some(ACME.to_string()),
        erp_id: "A-1".to_string(),
        name: "Acme".to_string(),
        rating: None,
        owner: json!({ "Name": "Ada" }),
    };
    for key in [erp(), LoadKey::id()] {
        let plan = bulk
            .load_plan("Account", key)
            .clear_when_null(["rating"])
            .compare_records(std::slice::from_ref(&account))
            .await
            .must();
        let RowPlan::Update { changes, .. } = &plan.rows()[0] else {
            panic!("{plan}");
        };
        assert_eq!(changes, &[change("Rating", Some("Cold"), None)]);
    }
    let error = bulk
        .load_plan("Contact", erp())
        .compare_records(&[account])
        .await
        .err()
        .must();
    assert!(
        error.to_string().contains("the records are Account"),
        "{error}"
    );
}

#[derive(Serialize)]
struct WithParent {
    #[serde(rename = "Erp_Id__c")]
    erp_id: &'static str,
    #[serde(rename = "Name")]
    name: &'static str,
    #[serde(rename = "Parent__c")]
    parent: &'static str,
    #[serde(rename = "Rating")]
    rating: Option<&'static str>,
}

impl SObject for WithParent {
    const NAME: &'static str = "Account";

    fn push_fields(_: &str, _: &mut Vec<String>) {}

    fn push_writable(out: &mut Vec<WritableField>) {
        out.push(WritableField::new("Erp_Id__c", "Erp_Id__c"));
        out.push(WritableField::create_only("Name", "Name"));
        out.push(WritableField::create_only("Parent__c", "Parent__c"));
        out.push(WritableField::create_only("Rating", "Rating"));
    }
}

#[tokio::test]
async fn create_only_fields_are_sent_for_new_records_alone() {
    let org = two_accounts();
    let (_server, client) = org.client().await;
    let bulk = client.bulk();
    let record = |erp_id| WithParent {
        erp_id,
        name: "Other",
        // Describe says that this field cannot be updated.
        parent: GLOBEX,
        rating: None,
    };
    let plan = bulk
        .load_plan("Account", erp())
        .compare_records(&[record("A-1"), record("A-3")])
        .await
        .must();
    assert_eq!(plan.rows()[0], RowPlan::Unchanged { id: id(ACME) });
    let RowPlan::Create { values, .. } = &plan.rows()[1] else {
        panic!("{plan}");
    };
    assert_eq!(values["Name"].as_deref(), Some("Other"));
    assert_eq!(values["Parent__c"].as_deref(), Some(GLOBEX));
}

#[tokio::test]
async fn a_bad_create_only_value_stops_new_records_alone() {
    let (_server, client) = two_accounts().client().await;
    let bulk = client.bulk();
    let record = |erp_id| WithParent {
        erp_id,
        name: "Other",
        parent: GLOBEX,
        // No longer in the picklist.
        rating: Some("Warm"),
    };
    let plan = bulk
        .load_plan("Account", erp())
        .compare_records(&[record("A-1"), record("A-3")])
        .await
        .must();
    assert_eq!(plan.rows()[0], RowPlan::Unchanged { id: id(ACME) });
    assert_eq!(
        plan.rows()[1],
        RowPlan::Invalid(vec![RowProblem::NotInPicklist {
            field: "Rating".to_string(),
            value: "Warm".to_string(),
        }])
    );
}

#[tokio::test]
async fn a_value_that_the_record_already_has_is_not_checked() {
    let org = FakeOrg::with(&[
        (
            ACME,
            &[
                ("Erp_Id__c", "A-1"),
                ("Name", "#N/A"),
                ("Rating", "Retired"),
            ],
        ),
        (GLOBEX, &[("Erp_Id__c", "A-2"), ("Name", "Globex")]),
    ]);
    let (_server, client) = org.client().await;
    let rows = [
        json!({ "Erp_Id__c": "A-1", "Name": "#N/A", "Rating": "Retired", "Revenue": 5 }),
        json!({ "Erp_Id__c": "A-2", "Name": "#N/A", "Rating": "Retired" }),
        json!({ "Erp_Id__c": "A-2x", "Name": "New", "Rating": "Retired" }),
        json!({ "Erp_Id__c": "lots", "Name": "New", "Revenue": "lots" }),
    ];
    let bulk = client.bulk();
    let plan = bulk.load_plan("Account", erp()).compare(&rows).await.must();
    assert_eq!(
        plan.rows()[0],
        RowPlan::Update {
            id: id(ACME),
            changes: vec![change("Revenue", None, Some("5"))],
        }
    );
    let retired = || RowProblem::NotInPicklist {
        field: "Rating".to_string(),
        value: "Retired".to_string(),
    };
    let problems: Vec<_> = plan.invalid().map(|(_, problems)| problems).collect();
    assert_eq!(
        problems,
        [
            &[RowProblem::ReservedText("Name".to_string()), retired()][..],
            &[retired()],
            &[RowProblem::WrongValue {
                field: "Revenue".to_string(),
                expected: "a number",
            }],
        ]
    );
}

#[tokio::test]
async fn a_value_of_the_wrong_type_is_a_problem_for_a_blank_field_too() {
    let (_server, client) = two_accounts().client().await;
    let bulk = client.bulk();
    let plan = bulk
        .load_plan("Account", erp())
        .compare(&[json!({ "Erp_Id__c": "A-2", "Parent__c": "nobody" })])
        .await
        .must();
    assert_eq!(plan.invalid().count(), 1);
}

#[tokio::test]
async fn an_unsupported_field_is_not_read_from_the_org() {
    let (server, client) = two_accounts().client().await;
    let rows = [
        json!({ "Erp_Id__c": "A-1", "Address": "1 Main St" }),
        json!({ "Erp_Id__c": "A-2", "Name": "Globex 2" }),
    ];
    let bulk = client.bulk();
    let plan = bulk.load_plan("Account", erp()).compare(&rows).await.must();
    assert!(matches!(plan.rows()[1], RowPlan::Update { .. }));
    let problems: Vec<_> = plan.invalid().map(|(_, problems)| problems).collect();
    assert_eq!(
        problems,
        [&[RowProblem::UnsupportedField("Address".to_string())]]
    );
    // Bulk API 2.0 refuses a query for a compound field.
    for request in server.received_requests().await.must() {
        let body = String::from_utf8_lossy(&request.body);
        assert!(!body.contains("Address"), "{body}");
    }
}
