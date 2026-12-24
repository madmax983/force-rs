//! `ForceClient::save` against a small mock org.

#![cfg(all(feature = "macros", feature = "bulk"))]

mod support;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use force::SObject;
use force::api::bulk::BulkPollPolicy;
use force::api::save::{RowOutcome, Save};
use force::client::ForceClient;
use serde::Serialize;
use serde_json::{Value, json};
use support::FixedToken;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const ID: &str = "001000000000001AAA";
const ID2: &str = "001000000000002AAA";

#[derive(Debug, Clone, Default, Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    id: Option<String>,
    name: String,
    rating: Option<String>,
    #[serde(rename = "Erp_Id__c")]
    erp_id: Option<String>,
    #[serde(rename = "Score__c")]
    #[force(read_only)]
    score: Option<f64>,
    #[serde(rename = "Region__c")]
    #[force(create_only)]
    region: Option<String>,
    #[force(lookup = "Parent.Erp_Id__c")]
    parent_erp: Option<String>,
    #[force(parent)]
    owner: Option<Owner>,
}

#[derive(Debug, Clone, Default, Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
#[force(object = "User")]
struct Owner {
    name: String,
}

fn account(id: Option<&str>, name: &str) -> Account {
    Account {
        id: id.map(str::to_string),
        name: name.to_string(),
        ..Account::default()
    }
}

/// An org that takes names of the form `Good`, `Bad`, and `Locked`.
#[derive(Default)]
struct Org {
    /// Each write: its method, path and body.
    writes: Vec<(String, String, String)>,
    /// How many more times a `Locked` record is locked.
    locks: usize,
    /// The status to answer writes with, from this write on.
    broken: Option<(usize, u16)>,
    /// Leaves the last result out.
    short: bool,
    next_id: usize,
    csv: String,
    operation: String,
}

#[derive(Clone, Default)]
struct FakeOrg(Arc<Mutex<Org>>);

impl FakeOrg {
    fn lock(&self) -> MutexGuard<'_, Org> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn writes(&self) -> Vec<(String, String, String)> {
        self.lock().writes.clone()
    }

    fn paths(&self) -> Vec<String> {
        self.writes()
            .into_iter()
            .map(|(method, path, _)| format!("{method} {path}"))
            .collect()
    }

    fn body(&self, index: usize) -> Value {
        serde_json::from_str(&self.lock().writes[index].2).unwrap_or_default()
    }

    async fn client(&self) -> anyhow::Result<(MockServer, ForceClient<FixedToken>)> {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(self.clone())
            .mount(&server)
            .await;
        let client = support::client(&server).await?;
        Ok((server, client))
    }
}

impl Respond for FakeOrg {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.lock().answer(request)
    }
}

impl Org {
    fn id(&mut self) -> String {
        self.next_id += 1;
        format!("0010000001{:05}AAA", self.next_id)
    }

    /// The error for a record, if the org refuses it.
    fn refusal(&mut self, name: &str) -> Option<(&'static str, &'static str)> {
        if name.starts_with("Bad") {
            return Some(("VALIDATION", "no"));
        }
        if name == "Locked" && self.locks > 0 {
            self.locks -= 1;
            return Some(("UNABLE_TO_LOCK_ROW", "busy"));
        }
        None
    }

    fn answer(&mut self, request: &Request) -> ResponseTemplate {
        let path = request.url.path().split('/').skip(4).collect::<Vec<_>>();
        let method = request.method.as_str();
        let body = String::from_utf8_lossy(&request.body).into_owned();
        if method != "GET" {
            self.writes
                .push((method.to_string(), path.join("/"), body.clone()));
            if let Some((from, status)) = self.broken
                && self.writes.len() > from
            {
                return ResponseTemplate::new(status)
                    .set_body_json(json!([{ "errorCode": "BROKEN", "message": "broken" }]));
            }
        }
        match path.as_slice() {
            ["composite", "sobjects", key @ ..] => {
                self.collections(&body, method == "POST", key.last().copied())
            }
            ["jobs", "ingest", .., "batches"] => {
                self.csv = body;
                ResponseTemplate::new(201)
            }
            ["jobs", "ingest", _, kind] => {
                ResponseTemplate::new(200).set_body_raw(self.results(kind), "text/csv")
            }
            ["jobs", ..] => {
                if let Some(operation) =
                    serde_json::from_str::<Value>(&body).unwrap_or_default()["operation"].as_str()
                {
                    self.operation = operation.to_string();
                }
                let state = if method == "GET" {
                    "JobComplete"
                } else {
                    "Open"
                };
                ResponseTemplate::new(200).set_body_json(json!({
                    "id": "750000000000001AAA", "operation": self.operation,
                    "object": "Account", "state": state,
                    "createdDate": "2026-01-01T00:00:00.000Z",
                    "createdById": "005000000000001AAA",
                }))
            }
            _ => ResponseTemplate::new(404),
        }
    }

    fn collections(&mut self, body: &str, create: bool, key: Option<&str>) -> ResponseTemplate {
        let body: Value = serde_json::from_str(body).unwrap_or_default();
        let records = body["records"].as_array().cloned().unwrap_or_default();
        assert!(records.len() <= 200, "{} records", records.len());
        let mut results = Vec::new();
        for record in &records {
            if let Some((code, message)) = self.refusal(record["Name"].as_str().unwrap_or("")) {
                results.push(json!({ "success": false, "errors": [
                    { "statusCode": code, "message": message, "fields": ["Name"] }
                ] }));
                continue;
            }
            let id = record["id"].as_str().map(str::to_string);
            let id = id.unwrap_or_else(|| self.id());
            let mut result = json!({ "id": id, "success": true, "errors": [] });
            if let Some(key) = key {
                result["created"] = (record[key] == "NEW").into();
            }
            assert_eq!(create, record["id"].is_null() && key.is_none());
            results.push(result);
        }
        if self.short {
            results.pop();
        }
        ResponseTemplate::new(200).set_body_json(results)
    }

    /// Job results, in reverse order: Salesforce does not keep the order.
    fn results(&mut self, kind: &str) -> String {
        let mut lines = self.csv.lines();
        let header = lines.next().unwrap_or_default().to_string();
        let name = header.split(',').position(|column| column == "Name");
        let rows: Vec<String> = lines.map(str::to_string).collect();
        let failed = kind == "failedResults";
        let extra = if failed { "sf__Error" } else { "sf__Created" };
        let mut out = vec![format!("sf__Id,{extra},{header}")];
        for row in rows.iter().rev() {
            let cells: Vec<&str> = row.split(',').collect();
            let name = name.map_or("", |name| cells[name]);
            let locked = name == "Locked" && self.locks > 0;
            let bad = name.starts_with("Bad") || locked;
            if bad != failed {
                continue;
            }
            if locked {
                out.push(format!(",UNABLE_TO_LOCK_ROW:busy:--,{row}"));
            } else if failed {
                out.push(format!(",VALIDATION:no:Name --,{row}"));
            } else {
                let id = match self.operation.as_str() {
                    "update" => cells[0].to_string(),
                    _ => self.id(),
                };
                let created = self.operation == "insert" || row.starts_with("NEW");
                out.push(format!("{id},{created},{row}"));
            }
        }
        if failed {
            self.locks = 0;
        }
        out.join("\n") + "\n"
    }
}

fn quick<T, A: force::auth::Authenticator>(save: Save<'_, T, A>) -> Save<'_, T, A> {
    let short = Duration::from_millis(1);
    save.lock_retries(2, short)
        .poll_policy(BulkPollPolicy::new(2, short, short))
}

#[tokio::test]
async fn records_with_an_id_are_updated_and_the_others_created() -> anyhow::Result<()> {
    let org = FakeOrg::default();
    let (_server, client) = org.client().await?;
    let accounts = [
        Account {
            region: Some("R".into()),
            parent_erp: Some("P-1".into()),
            score: Some(9.0),
            owner: Some(Owner { name: "Jo".into() }),
            ..account(None, "New")
        },
        Account {
            region: Some("R".into()),
            rating: Some("Hot".into()),
            ..account(Some("001000000000001"), "Old")
        },
        account(None, "Bad"),
        account(Some(""), "Blank"),
    ];
    let report = client.save(&accounts).await?;

    assert_eq!(
        org.paths(),
        ["PATCH composite/sobjects", "POST composite/sobjects"]
    );
    // The read-only score, the owner, and the create-only region of the update stay out.
    assert_eq!(
        org.body(0),
        json!({ "allOrNone": false, "records": [
            { "attributes": { "type": "Account" }, "id": ID, "Name": "Old", "Rating": "Hot" }
        ] })
    );
    assert_eq!(
        org.body(1)["records"][0],
        json!({ "attributes": { "type": "Account" }, "Name": "New", "Region__c": "R",
                "Parent": { "Erp_Id__c": "P-1" } })
    );
    assert_eq!((report.created(), report.updated()), (2, 1));
    assert_eq!(report.id(1).map(ToString::to_string).as_deref(), Some(ID));
    assert!(!report.is_complete());
    let failed: Vec<_> = report.failed().collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(
        (failed[0].index, failed[0].record.name.as_str()),
        (2, "Bad")
    );
    assert_eq!(failed[0].message, "[VALIDATION] no (fields: Name)");
    assert!(matches!(&failed[0].outcome, RowOutcome::Failed(e) if e.error_code == "VALIDATION"));
    Ok(())
}

#[tokio::test]
async fn requests_hold_200_records_and_results_keep_their_order() -> anyhow::Result<()> {
    let org = FakeOrg::default();
    let (_server, client) = org.client().await?;
    let accounts: Vec<_> = (0..450)
        .map(|n| account(None, if n % 7 == 0 { "Bad" } else { "Good" }))
        .collect();
    let report = client.save(&accounts).await?;
    assert_eq!(org.paths(), ["POST composite/sobjects"; 3]);
    for (index, outcome) in report.outcomes().iter().enumerate() {
        assert_eq!(
            matches!(outcome, RowOutcome::Failed(_)),
            index % 7 == 0,
            "{index}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn an_upsert_matches_by_external_id() -> anyhow::Result<()> {
    for bulk_above in [100, 0] {
        let org = FakeOrg::default();
        let (_server, client) = org.client().await?;
        let keyed = |key: &str| Account {
            erp_id: Some(key.into()),
            ..account(Some(ID), "Acme")
        };
        let accounts = [
            keyed("NEW"),
            keyed("OLD"),
            account(None, "No key"),
            keyed("X"),
            keyed("X"),
        ];
        let save = client.save(&accounts).upsert_by("Erp_Id__c");
        let report = quick(save).bulk_above(bulk_above).await?;
        let outcomes = report.outcomes();
        assert!(
            matches!(outcomes[0], RowOutcome::Created(_)),
            "{outcomes:?}"
        );
        assert!(
            matches!(outcomes[1], RowOutcome::Updated(_)),
            "{outcomes:?}"
        );
        assert!(
            matches!(&outcomes[2], RowOutcome::NotProcessed(why) if why.contains("no `Erp_Id__c`"))
        );
        for repeated in &outcomes[3..] {
            assert!(matches!(repeated, RowOutcome::NotProcessed(why) if why.contains("same key")));
        }
        if bulk_above == 0 {
            let job = org.body(0);
            assert_eq!(
                (&job["operation"], &job["externalIdFieldName"]),
                (&json!("upsert"), &json!("Erp_Id__c"))
            );
            assert_eq!(org.lock().csv, "Erp_Id__c,Name\nNEW,Acme\nOLD,Acme\n");
        } else {
            assert_eq!(org.paths(), ["PATCH composite/sobjects/Account/Erp_Id__c"]);
            assert_eq!(
                org.body(0)["records"][0],
                json!({ "attributes": { "type": "Account" }, "Erp_Id__c": "NEW", "Name": "Acme" })
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn only_locked_records_are_sent_again() -> anyhow::Result<()> {
    let accounts = [
        account(None, "Good"),
        account(None, "Locked"),
        account(None, "Bad"),
    ];
    for (locks, saved) in [(2, true), (3, false)] {
        let org = FakeOrg::default();
        org.lock().locks = locks;
        let (_server, client) = org.client().await?;
        let report = quick(client.save(&accounts)).await?;
        assert_eq!(report.id(1).is_some(), saved);
        assert!(report.id(0).is_some());
        assert_eq!(org.paths().len(), 3);
        for retry in [1, 2] {
            let records = org.body(retry)["records"].clone();
            assert_eq!(records.as_array().map(Vec::len), Some(1));
            assert_eq!(records[0]["Name"], "Locked");
        }
    }
    Ok(())
}

#[tokio::test]
async fn nothing_is_sent_after_a_request_that_fails() -> anyhow::Result<()> {
    let mut accounts: Vec<_> = (0..250).map(|_| account(None, "Good")).collect();
    accounts.push(account(Some(ID), "Old"));
    for status in [500, 400] {
        let org = FakeOrg::default();
        // The update works, and the first request with new records fails.
        org.lock().broken = Some((1, status));
        let (_server, client) = org.client().await?;
        let report = client.save(&accounts).await?;
        assert_eq!(org.paths().len(), 2);
        let outcomes = report.outcomes();
        // The server may have saved them before it answered 500.
        assert_eq!(matches!(outcomes[0], RowOutcome::Unknown(_)), status == 500);
        assert_eq!(
            matches!(outcomes[0], RowOutcome::NotProcessed(_)),
            status == 400
        );
        assert!(
            matches!(&outcomes[249], RowOutcome::NotProcessed(why) if why.contains("earlier request"))
        );
        assert!(matches!(outcomes[250], RowOutcome::Updated(_)));
        assert_eq!(report.failed().count(), 250);
    }
    Ok(())
}

#[tokio::test]
async fn results_that_do_not_fit_the_records_are_unknown() -> anyhow::Result<()> {
    let org = FakeOrg::default();
    org.lock().short = true;
    let (_server, client) = org.client().await?;
    let report = client
        .save(&[account(None, "A"), account(None, "B")])
        .await?
        .outcomes()
        .to_vec();
    assert!(
        report
            .iter()
            .all(|outcome| matches!(outcome, RowOutcome::Unknown(_)))
    );
    Ok(())
}

#[tokio::test]
async fn many_records_go_through_bulk() -> anyhow::Result<()> {
    let org = FakeOrg::default();
    let (_server, client) = org.client().await?;
    let accounts = [
        account(Some(ID), "Good"),
        Account {
            rating: Some("Hot".into()),
            parent_erp: Some("P-1".into()),
            score: Some(1.0),
            ..account(Some(ID2), "Bad")
        },
    ];
    let save = client.save(&accounts).clear_when_null(["Rating"]);
    let report = quick(save).bulk_above(1).await?;
    assert_eq!(
        org.lock().csv,
        format!("Id,Name,Rating,Parent.Erp_Id__c\n{ID},Good,#N/A,\n{ID2},Bad,Hot,P-1\n")
    );
    assert!(matches!(report.outcomes()[0], RowOutcome::Updated(_)));
    let failed: Vec<_> = report.failed().map(|f| (f.index, f.message)).collect();
    assert_eq!(failed, [(1, "[VALIDATION] no (fields: Name)".to_string())]);
    Ok(())
}

/// New records have no key, so results are matched by the whole row.
#[tokio::test]
async fn bulk_results_find_new_records_even_when_some_are_equal() -> anyhow::Result<()> {
    let org = FakeOrg::default();
    let (_server, client) = org.client().await?;
    let names = [
        "Good 1", "Bad 1", "Same", "Bad 2", "Same", "Good 2", "Bad 1",
    ];
    let accounts = names.map(|name| account(None, name));
    let report = quick(client.save(&accounts)).bulk_above(1).await?;
    for (name, outcome) in names.iter().zip(report.outcomes()) {
        assert_eq!(
            matches!(outcome, RowOutcome::Created(_)),
            !name.starts_with("Bad"),
            "{name}"
        );
    }
    let mut ids: Vec<_> = report
        .outcomes()
        .iter()
        .filter_map(RowOutcome::id)
        .collect();
    ids.dedup();
    assert_eq!(ids.len(), 4);
    Ok(())
}

#[tokio::test]
async fn a_row_that_bulk_found_locked_is_sent_again() -> anyhow::Result<()> {
    let org = FakeOrg::default();
    org.lock().locks = 1;
    let (_server, client) = org.client().await?;
    let accounts = [account(None, "Good"), account(None, "Locked")];
    let report = quick(client.save(&accounts)).bulk_above(1).await?;
    assert!(report.is_complete(), "{report:?}");
    // One row is not enough for a job.
    assert_eq!(
        org.paths().last().map(String::as_str),
        Some("POST composite/sobjects")
    );
    assert_eq!(
        org.body(org.paths().len() - 1)["records"][0]["Name"],
        "Locked"
    );
    Ok(())
}

#[tokio::test]
async fn rows_that_cannot_be_sent_do_not_stop_the_others() -> anyhow::Result<()> {
    let org = FakeOrg::default();
    let (_server, client) = org.client().await?;
    let accounts = [
        account(Some("nonsense"), "A"),
        account(None, "Good"),
        account(None, "#N/A"),
        account(None, "Good too"),
    ];
    let report = quick(client.save(&accounts)).bulk_above(1).await?;
    assert_eq!(report.created(), 2);
    let failed: Vec<_> = report.failed().map(|failure| failure.index).collect();
    assert_eq!(failed, [0, 2]);
    assert_eq!(org.lock().csv, "Name\nGood\nGood too\n");
    Ok(())
}

#[tokio::test]
async fn no_request_is_sent_without_something_to_write() -> anyhow::Result<()> {
    #[derive(Serialize, SObject)]
    #[serde(rename_all = "PascalCase")]
    #[force(object = "Account")]
    struct Rating {
        #[serde(rename(serialize = "record_id"))]
        id: String,
        rating: Option<String>,
    }
    let org = FakeOrg::default();
    let (_server, client) = org.client().await?;
    assert!(client.save::<Account>(&[]).await?.is_complete());
    let unchanged = [Rating {
        id: ID.into(),
        rating: None,
    }];
    let report = client.save(&unchanged).await?;
    assert!(matches!(report.outcomes()[0], RowOutcome::Unchanged(_)));
    assert_eq!(org.paths(), [""; 0]);

    // The second record is new: without the null it would get the field's default.
    let two = [
        Rating {
            id: ID.into(),
            rating: None,
        },
        Rating {
            id: String::new(),
            rating: None,
        },
    ];
    let report = client.save(&two).clear_when_null(["Rating"]).await?;
    assert_eq!((report.updated(), report.created()), (1, 1));
    for body in [org.body(0), org.body(1)] {
        assert_eq!(body["records"][0].get("Rating"), Some(&Value::Null));
    }
    let save = client.save(&two[1..]).clear_when_null(["Rating"]);
    assert_eq!(quick(save).bulk_above(0).await?.created(), 1);
    assert_eq!(org.lock().csv, "Rating\n#N/A\n");
    Ok(())
}

#[tokio::test]
async fn unusable_fields_are_refused_before_anything_is_sent() -> anyhow::Result<()> {
    let org = FakeOrg::default();
    let (_server, client) = org.client().await?;
    let accounts = [account(None, "A")];
    for save in [
        client.save(&accounts).upsert_by("Nope__c"),
        client.save(&accounts).upsert_by("Id"),
        client.save(&accounts).upsert_by("Parent.Erp_Id__c"),
        client.save(&accounts).clear_when_null(["Score__c"]),
        client.save(&accounts).clear_when_null(["Region__c"]),
        client
            .save(&accounts)
            .upsert_by("Erp_Id__c")
            .clear_when_null(["Erp_Id__c"]),
    ] {
        assert!(save.await.is_err());
    }
    assert_eq!(org.paths(), [""; 0]);
    Ok(())
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

    /// Both APIs report the outcome of the right record, whatever the mix.
    #[test]
    fn every_record_gets_its_own_outcome(
        records in proptest::collection::vec((proptest::bool::ANY, 0..3_usize), 0..250),
        bulk in proptest::bool::ANY,
    ) {
        let accounts: Vec<_> = records
            .iter()
            .enumerate()
            .map(|(index, (update, name))| {
                let id = format!("0010000002{index:05}AAA");
                account(update.then_some(id.as_str()), ["Good", "Bad", "Same"][*name])
            })
            .collect();
        let outcomes = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|runtime| runtime.block_on(async {
                let (_server, client) = FakeOrg::default().client().await?;
                let above = if bulk { 0 } else { usize::MAX };
                let report = quick(client.save(&accounts)).bulk_above(above).await?;
                anyhow::Ok(report.outcomes().to_vec())
            }));
        let outcomes = outcomes.map_err(|e| proptest::test_runner::TestCaseError::fail(e.to_string()))?;
        let mut created = std::collections::HashSet::new();
        for (account, outcome) in accounts.iter().zip(&outcomes) {
            let right = match (outcome, &account.id) {
                (RowOutcome::Failed(_), _) => account.name == "Bad",
                (RowOutcome::Updated(id), Some(sent)) => account.name != "Bad" && id.as_str() == sent,
                (RowOutcome::Created(id), None) => account.name != "Bad" && created.insert(id.clone()),
                _ => false,
            };
            proptest::prop_assert!(right, "{account:?} got {outcome:?}");
        }
        proptest::prop_assert_eq!(outcomes.len(), accounts.len());
    }
}

mod smart_ingest {
    use force::api::bulk::{JobOperation, SmartIngestResult};
    use force::error::{ForceError, Result};
    use futures::stream;

    use super::*;

    impl FakeOrg {
        fn uploads(&self) -> Vec<String> {
            self.writes()
                .into_iter()
                .filter(|(method, _, _)| method == "PUT")
                .map(|(_, _, body)| body)
                .collect()
        }

        async fn load(
            &self,
            operation: JobOperation,
            key: Option<&str>,
            max_bytes: usize,
            accounts: &[Account],
        ) -> anyhow::Result<Result<SmartIngestResult>> {
            let (_server, client) = self.client().await?;
            let bulk = client.bulk();
            let mut load = bulk
                .smart_ingest("Account", operation)
                .max_upload_bytes(max_bytes);
            if let Some(key) = key {
                load = load.external_id_field(key);
            }
            Ok(load.execute_records(stream::iter(accounts.to_vec())).await)
        }
    }

    fn accounts() -> [Account; 2] {
        [
            Account {
                region: Some("R".into()),
                parent_erp: Some("P-1".into()),
                score: Some(9.0),
                erp_id: Some("E-1".into()),
                owner: Some(Owner { name: "Jo".into() }),
                ..account(Some("001000000000001"), "Acme")
            },
            account(Some(ID2), "Burlington"),
        ]
    }

    #[tokio::test]
    async fn each_operation_uploads_the_columns_it_can_write() -> anyhow::Result<()> {
        for (operation, key, csv) in [
            (
                JobOperation::Insert,
                None,
                "Name,Rating,Erp_Id__c,Region__c,Parent.Erp_Id__c\nAcme,,E-1,R,P-1\nBurlington,,,,\n".to_string(),
            ),
            (
                JobOperation::Update,
                None,
                format!("Id,Name,Rating,Erp_Id__c,Parent.Erp_Id__c\n{ID},Acme,,E-1,P-1\n{ID2},Burlington,,,\n"),
            ),
            (
                JobOperation::Upsert,
                Some("Erp_Id__c"),
                "Erp_Id__c,Name,Rating,Region__c,Parent.Erp_Id__c\nE-1,Acme,,R,P-1\n,Burlington,,,\n".to_string(),
            ),
            (JobOperation::Delete, None, format!("Id\n{ID}\n{ID2}\n")),
        ] {
            let org = FakeOrg::default();
            org.load(operation, key, 1_000, &accounts()).await??;
            assert_eq!(org.uploads(), [csv]);
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_struct_that_does_not_fit_the_load_is_refused() -> anyhow::Result<()> {
        let org = FakeOrg::default();
        let error = org
            .load(JobOperation::Upsert, Some("Nope__c"), 1_000, &accounts())
            .await?;
        assert!(matches!(error, Err(ForceError::InvalidInput(m)) if m.contains("Nope__c")));

        let (_server, client) = org.client().await?;
        let bulk = client.bulk();
        let load = bulk.smart_ingest("Contact", JobOperation::Insert);
        let error = load.execute_records(stream::iter(accounts())).await;
        assert!(matches!(error, Err(ForceError::InvalidInput(m)) if m.contains("Contact")));
        assert_eq!(org.paths(), [""; 0]);
        Ok(())
    }

    #[tokio::test]
    async fn finished_jobs_are_kept_when_a_later_one_fails() -> anyhow::Result<()> {
        // A job is three writes: create, upload, close.
        for (broken_after, unfinished) in [(3, false), (4, false), (5, true)] {
            let org = FakeOrg::default();
            org.lock().broken = Some((broken_after, 400));
            let result = org
                .load(JobOperation::Insert, None, 70, &accounts())
                .await?;
            let Err(ForceError::SmartIngest(error)) = result else {
                anyhow::bail!("{result:?}");
            };
            assert_eq!(error.finished.len(), 1);
            assert_eq!(error.unfinished.is_some(), unfinished);
            let message = error.to_string();
            assert!(
                message.contains("broken") && message.contains("(1 job finished"),
                "{message}"
            );
            assert!(std::error::Error::source(&error).is_some());
        }
        Ok(())
    }

    /// Issue #1474: the size check used the header of the job before.
    #[tokio::test]
    async fn a_new_header_is_checked_before_the_job_before_it_runs() -> anyhow::Result<()> {
        #[derive(Serialize)]
        struct Loose {
            #[serde(rename = "Name")]
            name: &'static str,
            #[serde(rename = "LongField", skip_serializing_if = "Option::is_none")]
            long: Option<&'static str>,
        }
        let org = FakeOrg::default();
        let (_server, client) = org.client().await?;
        let bulk = client.bulk();
        let records = [("a", None), ("b", Some("xx"))].map(|(name, long)| Loose { name, long });
        let load = bulk
            .smart_ingest("Account", JobOperation::Insert)
            .max_upload_bytes(10);
        let error = load.execute_stream(stream::iter(records)).await;
        assert!(matches!(error, Err(ForceError::InvalidInput(m)) if m.contains("20 bytes")));
        // The first job was opened, and aborted without an upload.
        assert_eq!(org.uploads(), [""; 0]);
        assert_eq!(org.paths().len(), 2);
        assert_eq!(org.body(1)["state"], "Aborted");
        Ok(())
    }
}
